//! The build pipeline: read → profile → render → sort → encode → write.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;
use rustile_archive::{ArchiveFormat, ArchiveInfo, TileSink};
use rustile_core::{
    ColId, EXTENT, FeatureCollector, GeomKind, Profile, Progress, RenderedFeature, SourceFeature,
    TileCoord, Value,
};
use rustile_geom::{RenderOptions, WorldGeom, render};
use rustile_mlt::{TileEncoder, TileFormat};
use rustile_osm::NodeStoreKind;
use rustile_sort::{Backend, FeatureStore, Part, Tile, Writer};
use tracing::info;

use crate::indoor::{Interiors, Pieces};
use crate::progress::{Unit, report};
use crate::{land_cover, streets};

/// A combined map can include either or both extensions. A standalone archive has one.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Layers {
    Basemap { streets: bool, indoor: bool },
    StreetsOnly,
    IndoorOnly,
}

impl Layers {
    pub(crate) fn streets(self) -> bool {
        matches!(
            self,
            Self::StreetsOnly | Self::Basemap { streets: true, .. }
        )
    }

    pub(crate) fn indoor(self) -> bool {
        matches!(self, Self::IndoorOnly | Self::Basemap { indoor: true, .. })
    }

    pub(crate) fn standalone(self) -> bool {
        !matches!(self, Self::Basemap { .. })
    }
}

/// Settings of one build.
#[derive(Debug)]
pub(crate) struct BuildConfig {
    pub(crate) osm: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) format: TileFormat,
    pub(crate) mlt_shared_dict: bool,
    pub(crate) min_zoom: u8,
    pub(crate) max_zoom: u8,
    pub(crate) layers: Layers,
    /// osmdata `water-polygons-split-3857` (directory or `.shp`), for the ocean at high zooms.
    pub(crate) water_polygons: Option<PathBuf>,
    /// osmdata `simplified-water-polygons-split-3857`, for the ocean at low zooms.
    pub(crate) simplified_water_polygons: Option<PathBuf>,
    /// `[min_lon, min_lat, max_lon, max_lat]`; defaults to the bbox in the OSM file header, then
    /// to the bounding box of the nodes.
    pub(crate) bounds: Option<[f64; 4]>,
    /// Directory for temporary data; defaults to `<output>.tmp`.
    pub(crate) tmp_dir: Option<PathBuf>,
    /// How rendered features are sorted.
    pub(crate) store: Backend,
    /// Node store layout; `None` picks one from the input size.
    pub(crate) nodes: Option<NodeLayout>,
    /// Directory of Natural Earth shapefiles (`rustile_shortbread::natural_earth::SOURCES`), for
    /// the whole world at low zooms. The profile must be built with Natural Earth turned on.
    pub(crate) natural_earth: Option<PathBuf>,
    /// `VersaTiles` land cover archive, for the `land_cover` layer (see [`land_cover`]).
    pub(crate) land_cover: Option<PathBuf>,
    /// timezone-boundary-builder time zone polygons (directory or `.shp`, EPSG:4326), for the
    /// `timezones` layer.
    pub(crate) timezones: Option<PathBuf>,
    /// Wikipedia importance file. The profile must be built with its contents; it is named here
    /// for the checks and the checkpoint.
    pub(crate) importance: Option<PathBuf>,
}

impl BuildConfig {
    /// Whether some source covers the whole world at low zooms.
    fn whole_world(&self) -> bool {
        self.natural_earth.is_some() || self.land_cover.is_some()
    }
}

/// Which tiles are written: those overlapping the bounds, and every tile up to an optional zoom.
pub(crate) struct Coverage {
    /// `[min_x, min_y, max_x, max_y]` in normalized Web Mercator.
    world: [f64; 4],
    everywhere_until: Option<u8>,
}

impl Coverage {
    /// The tiles of a build of `bounds`: Natural Earth and the land cover span the whole world at
    /// low zooms, so tiles there are kept everywhere.
    fn for_build(bounds: [f64; 4], whole_world: bool) -> Self {
        Self::new(
            bounds,
            whole_world.then_some(rustile_shortbread::natural_earth::MAX_ZOOM),
        )
    }

    /// `bounds` is `[min_lon, min_lat, max_lon, max_lat]`.
    pub(crate) fn new(bounds: [f64; 4], everywhere_until: Option<u8>) -> Self {
        let [min_lon, min_lat, max_lon, max_lat] = bounds;
        let ([x0, y0], [x1, y1]) = (
            rustile_core::lon_lat_to_world(min_lon, max_lat),
            rustile_core::lon_lat_to_world(max_lon, min_lat),
        );
        Self {
            world: [x0, y0, x1, y1],
            everywhere_until,
        }
    }

    pub(crate) fn contains(&self, tile: TileCoord) -> bool {
        if self.everywhere_until.is_some_and(|z| tile.z <= z) {
            return true;
        }
        let n = f64::from(1u32 << tile.z);
        let (x0, y0) = (f64::from(tile.x) / n, f64::from(tile.y) / n);
        let w = self.world;
        x0 + 1.0 / n > w[0] && x0 < w[2] && y0 + 1.0 / n > w[1] && y0 < w[3]
    }
}

/// A profile with merging turned off.
pub(crate) struct NoMerge<P>(pub(crate) P);

impl<P: Profile> Profile for NoMerge<P> {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn layers(&self) -> &[rustile_core::LayerSchema] {
        self.0.layers()
    }
    fn process(&self, feature: &SourceFeature<'_>, out: &mut FeatureCollector) {
        self.0.process(feature, out);
    }
    fn keep_relation(&self, tags: &[(&str, &str)]) -> bool {
        self.0.keep_relation(tags)
    }
}

/// Node store layout (see `rustile_osm::NodeStoreKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeLayout {
    Sorted,
    Dense,
    Packed,
}

/// Inputs above this size use the packed node store. Below it the sorted store (16 bytes per
/// node, on the heap) is small enough and needs no file. On Europe (36 GB, 3.9 billion nodes)
/// packed took the build from 11:36 to 6:11 against dense: an 18 GB file written in order instead
/// of about 50 GB of a 108 GB sparse file written at random, and 0.9M major page faults instead
/// of 47M.
const PACKED_NODES_ABOVE: u64 = 10 << 30;

/// Simplification tolerance, buffer and minimum feature size, in tile units
/// (1 px of a 256 px tile = 16 units at extent 4096). Layers with a finer grid scale them.
const PX: f64 = EXTENT as f64 / 256.0;
pub(crate) const BUFFER: f64 = 4.0 * PX;
const TOLERANCE: f64 = 0.1 * PX;
pub(crate) const TOLERANCE_AT_MAX_ZOOM: f64 = 0.0625 * PX;
const MIN_SIZE_PX: f64 = 1.0;
const MIN_SIZE_PX_AT_MAX_ZOOM: f64 = 0.0625;

/// Features in parts that are being encoded or wait for an earlier part to be written, in bytes
/// before encoding. One tile, mostly at low zooms, can take as long as hundreds of parts at z14;
/// a wide window keeps the other threads busy meanwhile. Waiting parts only hold encoded tiles,
/// which are smaller.
const ENCODE_WINDOW_BYTES: usize = 512 << 20;

type Attrs = Arc<[(ColId, Value)]>;

/// Builds the geometry a profile asked for, from whatever the source holds.
pub(crate) trait Geometry {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom>;
}

/// Runs the profile on source features and renders what it emits into sortable entries.
pub(crate) struct Renderer<'p, P> {
    pub(crate) profile: &'p P,
    min_zoom: u8,
    max_zoom: u8,
    /// Takes the features of the indoor layers instead of the writer.
    interiors: Option<&'p Interiors>,
}

impl<'p, P: Profile> Renderer<'p, P> {
    /// This renderer, but holding back the indoor layers in `interiors`.
    pub(crate) fn holding(&self, interiors: Option<&'p Interiors>) -> Self {
        Self { interiors, ..*self }
    }

    pub(crate) fn process(
        &self,
        source: &SourceFeature<'_>,
        geometry: &dyn Geometry,
        out: &mut Writer<'_>,
    ) {
        let mut collector = FeatureCollector::new(self.max_zoom);
        self.profile.process(source, &mut collector);
        self.render(&mut collector, source.source_key(), geometry, out);
    }

    /// Renders the features emitted for one element, whose [`SourceFeature::source_key`] is
    /// `source`.
    pub(crate) fn render(
        &self,
        collector: &mut FeatureCollector,
        source: u64,
        geometry: &dyn Geometry,
        out: &mut Writer<'_>,
    ) {
        let mut pieces: Option<Pieces> = None;
        // Geometry of each kind is built at most once per source feature.
        let mut built: [Option<Option<WorldGeom>>; 3] = [None, None, None];
        for (seq, feature) in collector.drain().enumerate() {
            let extent = self.profile.layers()[usize::from(feature.layer.0)].extent;
            let scale = f64::from(extent) / f64::from(EXTENT);
            let slot = match feature.kind {
                GeomKind::Point => 0,
                GeomKind::Line => 1,
                GeomKind::Polygon => 2,
            };
            let Some(geom) = built[slot].get_or_insert_with(|| geometry.build(feature.kind)) else {
                continue;
            };
            let source_key = (source << 8) | (seq as u64 & 0xff);
            let mut attrs: Option<(usize, Attrs)> = None;
            let level = self.interiors.and_then(|_| Interiors::holds(feature.layer));
            for z in feature.min_zoom.max(self.min_zoom)..=feature.max_zoom.min(self.max_zoom) {
                let count = feature.attrs.iter().filter(|a| a.min_zoom <= z).count();
                let z_attrs = match &attrs {
                    Some((n, a)) if *n == count => a.clone(),
                    _ => {
                        let a: Attrs = feature.attrs_at(z).collect();
                        attrs = Some((count, a.clone()));
                        a
                    }
                };
                let at_max = z == self.max_zoom;
                // Features merged in this tile are filtered by size after merging instead, so
                // short pieces of a long road or small pieces of a large forest are kept to join.
                let merged = self.profile.merge(feature.layer, z).is_some();
                let min_size_px = if merged && (at_max || feature.min_pixel_size.is_none()) {
                    0.0
                } else if at_max {
                    MIN_SIZE_PX_AT_MAX_ZOOM
                } else {
                    feature.min_pixel_size.unwrap_or(MIN_SIZE_PX)
                };
                let opts = RenderOptions {
                    extent,
                    buffer: BUFFER * scale,
                    tolerance: if at_max {
                        TOLERANCE_AT_MAX_ZOOM * scale
                    } else {
                        TOLERANCE * scale
                    },
                    min_size: min_size_px * PX * scale,
                };
                let mut held = level.map(|level| {
                    let pieces = pieces.get_or_insert_default();
                    pieces.add_level(&z_attrs, level);
                    pieces
                });
                render(geom, z, &opts, |tile, geom| {
                    let key =
                        rustile_sort::pack_key(tile.tile_id(), feature.layer.0, feature.sort_key);
                    let piece = RenderedFeature {
                        tile,
                        layer: feature.layer,
                        geom,
                        attrs: z_attrs.clone(),
                    };
                    match &mut held {
                        Some(pieces) => pieces.add(key, source_key, &piece),
                        None => out.add(key, source_key, &piece),
                    }
                });
            }
        }
        if let (Some(interiors), Some(pieces)) = (self.interiors, pieces)
            && !pieces.is_empty()
        {
            interiors.add(source, geometry, pieces);
        }
    }
}

/// Reads the polygons of a shapefile source within `bounds` and renders them into `store`.
/// Shape ids are `first_id` plus the polygon's index: each source gets its own range (see
/// [`shape_ids`]), so that features stay unique per element.
fn read_shape_source<P: Profile>(
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    name: &str,
    path: &Path,
    bounds: [f64; 4],
    first_id: i64,
) -> Result<()> {
    let t = Instant::now();
    let before = store.len();
    let polygons = rustile_sources::read_polygons(path, bounds)
        .with_context(|| format!("reading {name} from {}", path.display()))?;
    let count = polygons.len();
    polygons.into_par_iter().enumerate().for_each_init(
        || store.writer(),
        |out, (i, polygon)| {
            let geometry = ShapeGeometry::Polygons(vec![polygon], None);
            let source = SourceFeature {
                source: name,
                geometry: &geometry,
                ..SourceFeature::new(
                    rustile_core::ElementKind::Shape,
                    first_id + i as i64,
                    &[],
                    true,
                )
            };
            renderer.process(&source, &geometry, out);
        },
    );
    info!(source = name, polygons = count, features = store.len() - before, elapsed = ?t.elapsed(), "shapes");
    Ok(())
}

enum ShapeGeometry {
    /// Polygons, and a point to put labels at instead of a point on the surface.
    Polygons(Vec<rustile_geom::Polygon>, Option<rustile_core::WorldPoint>),
    Line(Vec<rustile_core::WorldPoint>),
    Point(rustile_core::WorldPoint),
}

impl rustile_core::SourceGeometry for ShapeGeometry {
    fn area(&self) -> f64 {
        match self {
            Self::Polygons(p, _) => {
                rustile_geom::polygons_area(p)
                    * rustile_geom::WORLD_METERS
                    * rustile_geom::WORLD_METERS
            }
            _ => 0.0,
        }
    }
    fn length(&self) -> f64 {
        match self {
            Self::Line(l) => rustile_geom::line_length(l) * rustile_geom::WORLD_METERS,
            _ => 0.0,
        }
    }
}

impl Geometry for ShapeGeometry {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
        match (self, kind) {
            (Self::Polygons(p, _), GeomKind::Polygon) => Some(WorldGeom::Polygons(p.clone())),
            (Self::Polygons(_, Some(label)), GeomKind::Point) => Some(WorldGeom::Point(*label)),
            (Self::Polygons(p, None), GeomKind::Point) => {
                rustile_geom::point_on_surface(p).map(WorldGeom::Point)
            }
            (Self::Line(l), GeomKind::Line) => Some(WorldGeom::Line(l.clone())),
            (Self::Point(p), GeomKind::Point) => Some(WorldGeom::Point(*p)),
            _ => None,
        }
    }
}

/// The first shape id of the `n`th shape source: 2^32 ids each.
fn shape_ids(n: usize) -> i64 {
    (n as i64) << 32
}

/// Reads timezone-boundary-builder's time zone polygons that intersect `bounds`, clipped to it,
/// and renders them into `store`. Their ids follow the Natural Earth sources'.
fn read_timezones<P: Profile>(
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    path: &Path,
    bounds: [f64; 4],
) -> Result<()> {
    use rustile_sources::{Projection, ShapeGeom};
    let t = Instant::now();
    let before = store.len();
    let name = rustile_shortbread::TIMEZONES;
    let first_id = shape_ids(2 + rustile_shortbread::natural_earth::SOURCES.len());
    let shapes = rustile_sources::read_clipped_polygons(path, Projection::LonLat, bounds)
        .with_context(|| format!("reading {name} from {}", path.display()))?;
    let count = shapes.len();
    shapes.into_par_iter().enumerate().for_each_init(
        || store.writer(),
        |out, (i, shape)| {
            let ShapeGeom::Polygons(polygons) = shape.geom else {
                return;
            };
            let geometry = ShapeGeometry::Polygons(polygons, None);
            let tags: Vec<(&str, &str)> = shape
                .attrs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let source = SourceFeature {
                source: name,
                geometry: &geometry,
                ..SourceFeature::new(
                    rustile_core::ElementKind::Shape,
                    first_id + i as i64,
                    &tags,
                    true,
                )
            };
            renderer.process(&source, &geometry, out);
        },
    );
    info!(source = name, shapes = count, features = store.len() - before, elapsed = ?t.elapsed(), "shapes");
    Ok(())
}

/// Reads the Natural Earth shapefiles in `dir` and renders them into `store`.
fn read_natural_earth<P: Profile>(
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    dir: &Path,
) -> Result<()> {
    use rustile_sources::{Projection, ShapeGeom};
    let t = Instant::now();
    let before = store.len();
    // The files are read in parallel too: each is parsed on one thread.
    let sources = rustile_shortbread::natural_earth::SOURCES;
    sources.par_iter().enumerate().try_for_each(|(n, name)| {
        let first_id = shape_ids(2 + n);
        let path = dir.join(format!("{name}.shp"));
        let shapes =
            rustile_sources::read_shapes(&path, Projection::LonLat).with_context(|| {
                format!(
                    "reading {} (run `mise run data:natural-earth`)",
                    path.display()
                )
            })?;
        shapes.into_par_iter().enumerate().for_each_init(
            || store.writer(),
            |out, (i, shape)| {
                let label = match (shape.attr("label_x"), shape.attr("label_y")) {
                    (Some(x), Some(y)) => match (x.parse(), y.parse()) {
                        (Ok(x), Ok(y)) => Some(rustile_core::lon_lat_to_world(x, y)),
                        _ => None,
                    },
                    _ => None,
                };
                let geometry = match shape.geom {
                    ShapeGeom::Polygons(p) => ShapeGeometry::Polygons(p, label),
                    ShapeGeom::Line(l) => ShapeGeometry::Line(l),
                    ShapeGeom::Point(p) => ShapeGeometry::Point(p),
                };
                let closed = matches!(geometry, ShapeGeometry::Polygons(..));
                let tags: Vec<(&str, &str)> = shape
                    .attrs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let source = SourceFeature {
                    source: name,
                    geometry: &geometry,
                    ..SourceFeature::new(
                        rustile_core::ElementKind::Shape,
                        first_id + i as i64,
                        &tags,
                        closed,
                    )
                };
                renderer.process(&source, &geometry, out);
            },
        );
        anyhow::Ok(())
    })?;
    info!(source = "natural_earth", features = store.len() - before, elapsed = ?t.elapsed(), "shapes");
    Ok(())
}

/// The checkpointed feature store and bounds of an earlier run of this build, if any.
fn resume(
    features_dir: &Path,
    config: &BuildConfig,
    work: &Path,
    fingerprint: &str,
) -> Result<Option<(FeatureStore, [f64; 4])>> {
    let Some((store, meta)) = FeatureStore::open(features_dir, config.store)? else {
        return Ok(None);
    };
    if let Some(bounds) = parse_checkpoint(&meta, fingerprint) {
        Ok(Some((store, bounds)))
    } else {
        info!(dir = %work.display(), "discarding a checkpoint of a different build");
        store.remove();
        Ok(None)
    }
}

/// Runs a full build.
///
/// When reading and rendering took over [`CHECKPOINT_AFTER`], the rendered features are
/// checkpointed in the work directory before encoding. When a build fails or is killed after
/// that, rerunning it with the same inputs, settings and binary skips reading and goes straight
/// to encoding.
pub(crate) fn build(profile: &impl Profile, config: &BuildConfig) -> Result<()> {
    let started = Instant::now();
    validate(config)?;
    let max_zoom = config.max_zoom.min(rustile_sort::MAX_ZOOM);
    let renderer = Renderer {
        profile,
        min_zoom: config.min_zoom,
        max_zoom,
        interiors: None,
    };

    let work = work_dir(config);
    let features_dir = work.join("features");
    let fingerprint = fingerprint(profile, config)?;
    let resumed = resume(&features_dir, config, &work, &fingerprint)?;
    let (store, bounds) = if let Some((store, bounds)) = resumed {
        info!(
            features = store.len(),
            dir = %work.display(),
            "resuming from the checkpoint: skipping reading and rendering"
        );
        (store, bounds)
    } else {
        // Leftovers of a build that failed before its checkpoint.
        if work.exists() {
            std::fs::remove_dir_all(&work)
                .with_context(|| format!("removing {}", work.display()))?;
        }
        let store = FeatureStore::create(&features_dir, config.store)
            .with_context(|| format!("creating the feature store in {}", work.display()))?;
        let bounds = read_sources(&renderer, config, &store, &work)?;
        // Only worth it when rendering again would take a while: the checkpoint writes the
        // features still in memory.
        if started.elapsed() >= CHECKPOINT_AFTER {
            let t = Instant::now();
            if store.checkpoint(&checkpoint_meta(&fingerprint, bounds))? {
                info!(elapsed = ?t.elapsed(), "checkpoint written");
            }
        }
        (store, bounds)
    };
    let coverage = Coverage::for_build(bounds, config.whole_world());
    let attribution = attribution(config)?;

    let t = Instant::now();
    let mut layers = profile.layers().to_vec();
    if config.layers.streets() {
        layers.extend(streets::layers());
    }
    // Keep the original layer IDs for the encoder and the indoor building lookup.
    // Only the archive metadata needs a compact list of the layers we actually write.
    let advertised = if config.layers.standalone() {
        &layers[rustile_shortbread::BASE_LAYERS..]
    } else {
        &layers
    };
    let mut sink = TileSink::create(
        &config.output,
        &archive_info(
            profile.name(),
            advertised,
            config.format,
            config.min_zoom,
            max_zoom,
            bounds,
            config.whole_world(),
            attribution.as_deref(),
        ),
    )
    .with_context(|| format!("creating {}", config.output.display()))?;
    let encoder = TileEncoder::new(&layers, config.format).with_shared_dict(config.mlt_shared_dict);
    let progress = Progress::new(store.len());
    let (tile_count, bytes) = report("encoding", Unit::Count, &progress, || {
        encode_tiles(
            profile, max_zoom, &coverage, &store, &encoder, &mut sink, &progress,
        )
    })?;
    sink.finish()?;
    store.remove();
    let _ = std::fs::remove_dir_all(&work);
    info!(
        tiles = tile_count,
        raw_mib = format!("{:.2}", bytes as f64 / 1_048_576.0),
        elapsed = ?t.elapsed(),
        "encoded and written"
    );

    let size = std::fs::metadata(&config.output)?.len();
    info!(
        output = %config.output.display(),
        size_mib = format!("{:.2}", size as f64 / 1_048_576.0),
        total = ?started.elapsed(),
        "done"
    );
    Ok(())
}

/// The credits of a build that uses more than public domain data and OSM, whose own credit maps
/// already carry: the land cover licence requires naming its authors.
fn attribution(config: &BuildConfig) -> Result<Option<String>> {
    let Some(path) = &config.land_cover else {
        return Ok(None);
    };
    Ok(land_cover::check(path)?
        .attribution
        .map(|credits| with_osm_credit(&credits)))
}

/// `credits` (separated by ` · `) with OSM's among them, each once: an archive joined from two
/// downloads repeats them.
fn with_osm_credit(credits: &str) -> String {
    const OSM: &str =
        r#"<a href="https://www.openstreetmap.org/copyright">© OpenStreetMap contributors</a>"#;
    let mut all = Vec::new();
    if !credits.contains("openstreetmap.org/copyright") {
        all.push(OSM);
    }
    for credit in credits.split(" · ") {
        if !all.contains(&credit) {
            all.push(credit);
        }
    }
    all.join(" · ")
}

/// Archive information of a build: with a whole-world source, clients may ask for any tile.
#[expect(clippy::too_many_arguments, reason = "plain values gathered once")]
fn archive_info<'a>(
    name: &'static str,
    layers: &'a [rustile_core::LayerSchema],
    format: TileFormat,
    min_zoom: u8,
    max_zoom: u8,
    bounds: [f64; 4],
    whole_world: bool,
    attribution: Option<&'a str>,
) -> ArchiveInfo<'a> {
    ArchiveInfo {
        name,
        mlt: matches!(format, TileFormat::Mlt(_)),
        min_zoom,
        max_zoom,
        attribution,
        bounds: if whole_world {
            [-180.0, -85.051_128, 180.0, 85.051_128]
        } else {
            bounds
        },
        center: [
            f64::midpoint(bounds[0], bounds[2]),
            f64::midpoint(bounds[1], bounds[3]),
        ],
        layers,
    }
}

/// Reads the OSM file and the shape sources into `store`. Returns the map bounds.
fn read_sources<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    store: &FeatureStore,
    work: &Path,
) -> Result<[f64; 4]> {
    let started = Instant::now();
    let header_bounds = rustile_osm::header_bounds(&config.osm)
        .with_context(|| format!("reading the header of {}", config.osm.display()))?;
    let node_store = node_store_kind(config, work)?;
    let streets = if config.layers.streets() {
        // Each of the street stage's three sorts gets half the feature sort's budget.
        let budget = match config.store {
            Backend::Spill { budget } => budget / 2,
            Backend::Fjall => 1 << 30,
        };
        Some(streets::Extension::new(
            u8::try_from(renderer.profile.layers().len()).expect("below 256 layers"),
            config
                .bounds
                .or(header_bounds)
                .map(|b| Coverage::new(b, None)),
            &work.join("streets"),
            budget,
        )?)
    } else {
        None
    };
    let interiors = config
        .layers
        .indoor()
        .then(|| Interiors::create(&work.join("indoor")))
        .transpose()?;
    let node_bounds = crate::osm_source::read(
        &config.osm,
        renderer,
        store,
        &node_store,
        &work.join("osm"),
        streets,
        interiors,
    )?;
    let bounds = config
        .bounds
        .or(header_bounds)
        .or(node_bounds)
        .unwrap_or([-180.0, -85.0, 180.0, 85.0]);
    for (n, (name, path)) in [
        (
            "simplified_water_polygons",
            &config.simplified_water_polygons,
        ),
        ("water_polygons", &config.water_polygons),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(path) = path {
            read_shape_source(renderer, store, name, path, bounds, shape_ids(n))?;
        }
    }
    if let Some(dir) = &config.natural_earth {
        read_natural_earth(renderer, store, dir)?;
    }
    if let Some(path) = &config.land_cover {
        let coverage = Coverage::for_build(bounds, true);
        land_cover::read(path, store, &coverage, renderer.min_zoom, renderer.max_zoom)?;
    }
    if let Some(path) = &config.timezones {
        read_timezones(renderer, store, path, bounds)?;
    }
    info!(
        features = store.len(),
        disk_mib = store.disk_space() / 1_048_576,
        elapsed = ?started.elapsed(),
        "rendered"
    );
    Ok(bounds)
}

/// Where a build keeps its temporary data: `<tmp-dir>/rustile-<output name>`, or
/// `<output>.tmp`. Always a directory of our own, since it is deleted.
fn work_dir(config: &BuildConfig) -> PathBuf {
    let name = config.output.file_name().unwrap_or_default();
    if let Some(dir) = &config.tmp_dir {
        let mut sub = std::ffi::OsString::from("rustile-");
        sub.push(name);
        dir.join(sub)
    } else {
        let mut path = config.output.as_os_str().to_owned();
        path.push(".tmp");
        PathBuf::from(path)
    }
}

/// What the rendered features depend on: the binary, the inputs and the rendering settings.
/// A checkpoint is reused only when this is unchanged.
fn fingerprint(profile: &impl Profile, config: &BuildConfig) -> Result<String> {
    let file = |path: &Path| -> Result<String> {
        let m = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
        let modified = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(format!("{} {} {modified}", path.display(), m.len()))
    };
    let mut lines = vec![
        format!("version {}", env!("CARGO_PKG_VERSION")),
        format!("exe {}", file(&std::env::current_exe()?)?),
        format!("osm {}", file(&config.osm)?),
        format!("profile {}", profile.name()),
        format!(
            "streets {}",
            if config.layers.streets() {
                "profiles-v3"
            } else {
                "false"
            }
        ),
        format!("indoor {}", config.layers.indoor()),
        format!("standalone {}", config.layers.standalone()),
        format!("zooms {} {}", config.min_zoom, config.max_zoom),
        format!("bounds {:?}", config.bounds),
    ];
    for (name, path) in [
        ("water", &config.water_polygons),
        ("simplified_water", &config.simplified_water_polygons),
        ("natural_earth", &config.natural_earth),
        ("land_cover", &config.land_cover),
        ("timezones", &config.timezones),
        ("importance", &config.importance),
    ] {
        lines.push(match path {
            Some(path) => format!("{name} {}", file(path)?),
            None => format!("{name} -"),
        });
    }
    // Merging changes how features are filtered while rendering (`--no-merge`).
    let merge: Vec<String> = (0..profile.layers().len())
        .flat_map(|layer| {
            let layer = rustile_core::LayerId(u8::try_from(layer).expect("below 256 layers"));
            (0..=rustile_sort::MAX_ZOOM).map(move |z| format!("{:?}", profile.merge(layer, z)))
        })
        .collect();
    lines.push(format!("merge {}", merge.join(",")));
    Ok(lines.join("\n"))
}

/// Builds whose reading and rendering take longer than this checkpoint the rendered features.
const CHECKPOINT_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

const CHECKPOINT_BOUNDS: &str = "\n-- bounds ";

fn checkpoint_meta(fingerprint: &str, bounds: [f64; 4]) -> String {
    let [a, b, c, d] = bounds;
    format!("{fingerprint}{CHECKPOINT_BOUNDS}{a} {b} {c} {d}")
}

/// The bounds saved with a checkpoint, when it was made by a build with `fingerprint`.
fn parse_checkpoint(meta: &str, fingerprint: &str) -> Option<[f64; 4]> {
    let (saved, bounds) = meta.split_once(CHECKPOINT_BOUNDS)?;
    if saved != fingerprint {
        return None;
    }
    let v: Vec<f64> = bounds
        .split(' ')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    v.try_into().ok()
}

fn validate_zooms(config: &BuildConfig, problems: &mut Vec<String>) {
    for (enabled, flag, zoom) in [
        (config.layers.streets(), "--streets", streets::ZOOM),
        (
            config.layers.indoor(),
            "--indoor",
            rustile_shortbread::INDOOR_ZOOM,
        ),
    ] {
        if enabled {
            if config.layers.standalone() {
                if config.min_zoom != zoom || config.max_zoom != zoom {
                    problems.push(format!(
                        "{flag}-only requires --min-zoom {zoom} and --max-zoom {zoom}"
                    ));
                }
            } else if config.max_zoom != zoom {
                problems.push(format!("{flag} requires --max-zoom {zoom}"));
            }
        }
    }
    if config.min_zoom > config.max_zoom {
        problems.push(format!(
            "--min-zoom {} is above --max-zoom {}",
            config.min_zoom, config.max_zoom
        ));
    }
    if config.max_zoom > rustile_sort::MAX_ZOOM {
        problems.push(format!(
            "--max-zoom {} is above the highest supported zoom, {}",
            config.max_zoom,
            rustile_sort::MAX_ZOOM
        ));
    }
}

/// Checks the inputs and settings before the long read, and reports every problem at once.
pub(crate) fn validate(config: &BuildConfig) -> Result<()> {
    let mut problems = Vec::new();
    if !config.osm.is_file() {
        problems.push(format!("--osm {}: no such file", config.osm.display()));
    }
    if let Err(e) = ArchiveFormat::of(&config.output) {
        problems.push(format!("--output: {e}"));
    }
    if config.output.is_dir() {
        problems.push(format!(
            "--output {}: is a directory",
            config.output.display()
        ));
    }
    let parent = config
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        problems.push(format!(
            "--output: directory {} does not exist",
            parent.display()
        ));
    }
    validate_zooms(config, &mut problems);
    if let Some([min_lon, min_lat, max_lon, max_lat]) = config.bounds {
        let lon = -180.0..=180.0;
        let lat = -90.0..=90.0;
        let inside = lon.contains(&min_lon)
            && lon.contains(&max_lon)
            && lat.contains(&min_lat)
            && lat.contains(&max_lat);
        if !inside || min_lon >= max_lon || min_lat >= max_lat {
            problems.push(
                "--bounds must be min_lon,min_lat,max_lon,max_lat within the world".to_owned(),
            );
        }
    }
    for (flag, path) in [
        ("--water-polygons", &config.water_polygons),
        (
            "--simplified-water-polygons",
            &config.simplified_water_polygons,
        ),
        ("--timezones", &config.timezones),
        ("--importance", &config.importance),
    ] {
        if let Some(path) = path
            && !path.exists()
        {
            problems.push(format!("{flag} {}: not found", path.display()));
        }
    }
    if let Some(dir) = &config.natural_earth {
        let missing: Vec<&str> = rustile_shortbread::natural_earth::SOURCES
            .iter()
            .copied()
            .filter(|name| !dir.join(format!("{name}.shp")).is_file())
            .collect();
        if !missing.is_empty() {
            problems.push(format!(
                "--natural-earth {}: missing {} (run `mise run data:natural-earth`)",
                dir.display(),
                missing.join(", ")
            ));
        }
    }
    if let Some(path) = &config.land_cover
        && let Err(e) = land_cover::check(path)
    {
        problems.push(format!("--land-cover {e:#}"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("invalid build settings:\n  {}", problems.join("\n  "))
    }
}

/// Picks the node store layout: as configured, else packed for inputs above
/// [`PACKED_NODES_ABOVE`] and sorted below.
fn node_store_kind(config: &BuildConfig, tmp: &Path) -> Result<NodeStoreKind> {
    let layout = match config.nodes {
        Some(layout) => layout,
        None if std::fs::metadata(&config.osm)?.len() > PACKED_NODES_ABOVE => NodeLayout::Packed,
        None => NodeLayout::Sorted,
    };
    info!(?layout, "node store");
    Ok(match layout {
        NodeLayout::Sorted => NodeStoreKind::Sorted,
        NodeLayout::Dense => NodeStoreKind::Dense(tmp.join("nodes")),
        NodeLayout::Packed => NodeStoreKind::Packed(tmp.join("nodes")),
    })
}

/// Merges (see `Profile::merge`) and encodes every tile of `store` into `sink`. Returns the tile
/// count and encoded bytes.
///
/// The store is cut into parts of whole tiles. Each is read, merged and encoded on the rayon
/// pool, many at once, and this thread writes them in order.
fn encode_tiles(
    profile: &impl Profile,
    max_zoom: u8,
    coverage: &Coverage,
    store: &FeatureStore,
    encoder: &TileEncoder<'_>,
    sink: &mut TileSink,
    progress: &Progress,
) -> Result<(usize, usize)> {
    let encode_part = |part: Part| -> Result<Vec<(TileCoord, Vec<u8>)>> {
        let batch = part.load()?;
        let mut encoded = Vec::new();
        for tile in batch.tiles() {
            encoded.extend(encode_tile(profile, max_zoom, coverage, encoder, &tile)?);
            progress.add(tile.features().len() as u64);
        }
        Ok(encoded)
    };
    let encode_part = &encode_part;
    let mut parts = store.parts()?;
    // At least two parts per thread, so that none waits for this thread to start the next.
    let window = (ENCODE_WINDOW_BYTES / parts.part_bytes()).max(2 * rayon::current_num_threads());
    let mut bytes = 0usize;
    let mut tile_count = 0usize;
    rayon::in_place_scope(|scope| -> Result<()> {
        // The parts in the window, in order, each with a channel for its one result.
        let mut started = VecDeque::with_capacity(window);
        loop {
            while started.len() < window
                && let Some(part) = parts.next()
            {
                let part = part?;
                let (send, result) = std::sync::mpsc::sync_channel(1);
                // Sending fails when this thread gave up after an error.
                scope.spawn(move |_| drop(send.send(encode_part(part))));
                started.push_back(result);
            }
            let Some(result) = started.pop_front() else {
                return Ok(());
            };
            let encoded = result.recv().context("encoding tiles panicked")??;
            tile_count += encoded.len();
            for (tile, data) in encoded {
                bytes += data.len();
                sink.add(tile, &data)?;
            }
        }
    })?;
    Ok((tile_count, bytes))
}

/// Merges (see `Profile::merge`) and encodes the features of one tile. `None` when the tile is
/// empty or outside `coverage`.
fn encode_tile(
    profile: &impl Profile,
    max_zoom: u8,
    coverage: &Coverage,
    encoder: &TileEncoder<'_>,
    tile: &Tile<'_>,
) -> Result<Option<(TileCoord, Vec<u8>)>> {
    let features = tile
        .features()
        .map(rustile_core::decode_feature)
        .collect::<Result<Vec<_>, _>>()?;
    let Some(first) = features.first() else {
        return Ok(None);
    };
    let coord = first.tile;
    // Features reaching past the bounds (a ferry route out to sea) do not get tiles there.
    if !coverage.contains(coord) {
        return Ok(None);
    }
    // The max zoom keeps finer detail for overzooming, as in rendering.
    let (min_px, max_tolerance_px) = if coord.z == max_zoom {
        (MIN_SIZE_PX_AT_MAX_ZOOM, TOLERANCE_AT_MAX_ZOOM / PX)
    } else {
        (MIN_SIZE_PX, f64::INFINITY)
    };
    let features = crate::merge::merge_tile(features, min_px * PX, |l| {
        profile
            .merge(l, coord.z)
            .map(|px| px.min(max_tolerance_px) * PX)
    });
    Ok(Some((coord, encoder.encode(&features)?)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use rustile_mlt::mlt_core::PropValue;

    #[test]
    fn checkpoint_meta_round_trips() {
        use super::{checkpoint_meta, parse_checkpoint};
        let meta = checkpoint_meta("osm a 1 2\nzooms 0 14", [20.5, 43.0, 29.75, 48.25]);
        assert_eq!(
            parse_checkpoint(&meta, "osm a 1 2\nzooms 0 14"),
            Some([20.5, 43.0, 29.75, 48.25])
        );
        assert_eq!(parse_checkpoint(&meta, "osm a 1 3\nzooms 0 14"), None);
    }

    #[test]
    fn credits_name_osm_and_repeat_nobody() {
        let osm = r#"<a href="https://www.openstreetmap.org/copyright">OSM</a>"#;
        let twice = format!("{osm} · ESA · {osm} · ESA");
        assert_eq!(with_osm_credit(&twice), format!("{osm} · ESA"));
        assert!(with_osm_credit("ESA").ends_with("contributors</a> · ESA"));
    }

    #[test]
    fn work_dir_is_our_own() {
        use std::path::PathBuf;
        let mut config = test_config(PathBuf::from("out/romania.pmtiles"));
        assert_eq!(work_dir(&config), PathBuf::from("out/romania.pmtiles.tmp"));
        // Never the given directory itself: it is deleted after the build.
        config.tmp_dir = Some(PathBuf::from("/tmp"));
        assert_eq!(
            work_dir(&config),
            PathBuf::from("/tmp/rustile-romania.pmtiles")
        );
    }

    #[test]
    fn tiles_outside_bounds_are_skipped() {
        use super::{Coverage, TileCoord};
        let romania = [20.2, 43.6, 29.7, 48.3];
        let c = Coverage::new(romania, None);
        assert!(c.contains(TileCoord::new(0, 0, 0)));
        assert!(c.contains(TileCoord::new(14, 9379, 5929))); // Bucharest
        assert!(!c.contains(TileCoord::new(14, 9900, 6000))); // Black Sea, far east
        assert!(!c.contains(TileCoord::new(7, 0, 0)));
        // With world coverage up to z5.
        let c = Coverage::new(romania, Some(5));
        assert!(c.contains(TileCoord::new(5, 0, 0)));
        assert!(!c.contains(TileCoord::new(6, 0, 0)));
    }

    use rustile_mlt::MltTarget;
    use rustile_shortbread::Shortbread;

    use super::*;

    fn test_config(output: PathBuf) -> BuildConfig {
        BuildConfig {
            osm: PathBuf::new(),
            output,
            format: TileFormat::Mvt,
            mlt_shared_dict: false,
            min_zoom: 0,
            max_zoom: 14,
            layers: Layers::Basemap {
                streets: false,
                indoor: false,
            },
            water_polygons: None,
            simplified_water_polygons: None,
            bounds: None,
            tmp_dir: None,
            store: Backend::Spill { budget: 1 << 20 },
            nodes: None,
            natural_earth: None,
            land_cover: None,
            timezones: None,
            importance: None,
        }
    }

    /// Builds Monaco as MLT and MVT (when `mise run data:monaco` was run) and checks that both
    /// archives decode to the same features.
    #[test]
    fn monaco_mlt_and_mvt_agree() {
        let osm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
        if !osm.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rustile-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut layers = Vec::new();
        for (name, format) in [
            ("mlt", TileFormat::Mlt(MltTarget::Web)),
            ("mvt", TileFormat::Mvt),
        ] {
            let output = dir.join(format!("monaco-{name}.pmtiles"));
            let config = BuildConfig {
                osm: osm.clone(),
                format,
                ..test_config(output.clone())
            };
            build(&Shortbread::default(), &config).unwrap();
            layers.push(crate::inspect::inspect(&output).unwrap().layers);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(layers[0], layers[1]);
        assert!(layers[0]["streets"] > 100); // merged at every zoom
        assert!(layers[0]["buildings"] > 1000);
    }

    /// A separate archive must reproduce the combined layers tile for tile, including
    /// building IDs, geometry, attributes and feature order.
    fn check_standalone(config: &BuildConfig) {
        let mut expected = std::collections::BTreeMap::new();
        crate::inspect::for_each_tile(&config.output, |coord, _, _, layers| {
            let selected: Vec<_> = layers
                .iter()
                .filter(|l| {
                    if config.layers.indoor() {
                        l.name().starts_with("indoor_")
                    } else {
                        streets::layers()
                            .iter()
                            .any(|schema| schema.name == l.name())
                    }
                })
                .cloned()
                .collect();
            if !selected.is_empty() {
                expected.insert((coord.x, coord.y), selected);
            }
            Ok(())
        })
        .unwrap();
        assert!(!expected.is_empty());
        let profile = Shortbread {
            indoor: config.layers.indoor(),
            standalone: true,
            ..Shortbread::default()
        };
        let single = BuildConfig {
            osm: config.osm.clone(),
            format: config.format,
            min_zoom: 15,
            max_zoom: 15,
            layers: if config.layers.indoor() {
                Layers::IndoorOnly
            } else {
                Layers::StreetsOnly
            },
            ..test_config(config.output.with_file_name(format!(
                "only-{}",
                config.output.file_name().unwrap().to_string_lossy()
            )))
        };
        build(&profile, &single).unwrap();
        crate::inspect::for_each_tile(&single.output, |coord, _, _, layers| {
            assert_eq!(coord.z, 15);
            assert_eq!(expected.remove(&(coord.x, coord.y)).unwrap(), layers);
            Ok(())
        })
        .unwrap();
        assert!(expected.is_empty());
    }

    #[test]
    fn monaco_indoor_extends_only_z15_in_both_formats() {
        let osm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
        if !osm.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rustile-indoor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = BuildConfig {
            osm,
            min_zoom: 14,
            max_zoom: 15,
            ..test_config(dir.join("base.pmtiles"))
        };
        build(&Shortbread::default(), &config).unwrap();
        let base = crate::inspect::inspect(&config.output).unwrap().layers;
        config.layers = Layers::Basemap {
            indoor: true,
            streets: false,
        };
        let profile = Shortbread {
            indoor: true,
            ..Shortbread::default()
        };
        let mut counts = Vec::new();
        for (name, format) in [
            ("mlt.pmtiles", TileFormat::Mlt(MltTarget::Web)),
            ("mvt.mbtiles", TileFormat::Mvt),
        ] {
            config.output = dir.join(name);
            config.format = format;
            build(&profile, &config).unwrap();
            let mut buildings: [BTreeSet<String>; 2] = Default::default();
            crate::inspect::for_each_tile(&config.output, |coord, _, _, layers| {
                for layer in layers.iter().filter(|l| l.name().starts_with("indoor_")) {
                    assert_eq!((coord.z, layer.extent().get()), (15, 8192));
                    let names = layer.property_names();
                    // Left out of a tile in which nothing has a building.
                    let Some(column) = names.iter().position(|n| n == "building") else {
                        continue;
                    };
                    let outlines = usize::from(layer.name() == "indoor_buildings");
                    for f in layer.features() {
                        let id = &f.properties()[column];
                        if !matches!(id, PropValue::F64(None)) {
                            buildings[outlines].insert(format!("{id:?}"));
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
            // Every building that a feature names has an outline, and no other does.
            assert!(!buildings[0].is_empty());
            assert_eq!(buildings[0], buildings[1]);
            let mut layers = crate::inspect::inspect(&config.output).unwrap().layers;
            check_standalone(&config);
            counts.push(layers.clone());
            assert!(layers["indoor_lines"] > 50 && layers["indoor_points"] > 50);
            layers.retain(|name, _| !name.starts_with("indoor_"));
            assert_eq!(layers, base);
        }
        assert_eq!(counts[0], counts[1]);
        config.max_zoom = 14;
        let problems = validate(&config).unwrap_err().to_string();
        assert!(problems.contains("--indoor"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn monaco_streets_extend_only_z15_in_both_formats() {
        let osm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
        if !osm.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rustile-streets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let profile = Shortbread::default();
        let mut config = BuildConfig {
            osm,
            min_zoom: 14,
            max_zoom: 15,
            ..test_config(dir.join("base.pmtiles"))
        };
        build(&profile, &config).unwrap();
        let base = crate::inspect::inspect(&config.output).unwrap().layers;
        let checkpoint = fingerprint(&profile, &config).unwrap();
        config.layers = Layers::Basemap {
            streets: true,
            indoor: false,
        };
        assert_ne!(checkpoint, fingerprint(&profile, &config).unwrap());
        let mut counts = Vec::new();
        for (name, format) in [
            ("mlt.pmtiles", TileFormat::Mlt(MltTarget::Web)),
            ("mvt.mbtiles", TileFormat::Mvt),
        ] {
            config.output = dir.join(name);
            config.format = format;
            build(&profile, &config).unwrap();
            let mut combined = false;
            crate::inspect::for_each_tile(&config.output, |coord, _, _, layers| {
                let has = |name: &str| layers.iter().any(|l| l.name() == name);
                if coord.z < 15 {
                    assert!(streets::layers().iter().all(|l| !has(l.name)));
                }
                combined |= has("streets") && has("street_parts") && has("lane_markings");
                Ok(())
            })
            .unwrap();
            assert!(combined);
            let mut layers = crate::inspect::inspect(&config.output).unwrap().layers;
            check_standalone(&config);
            counts.push(layers.clone());
            for layer in streets::layers() {
                assert!(
                    layers.remove(layer.name).is_some_and(|count| count > 0),
                    "{}",
                    layer.name
                );
            }
            assert_eq!(layers, base);
        }
        assert_eq!(counts[0], counts[1]);
        config.max_zoom = 14;
        assert!(
            validate(&config)
                .unwrap_err()
                .to_string()
                .contains("--streets")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
