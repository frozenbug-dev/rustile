//! The build pipeline: read → profile → render → sort → encode → write.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;
use rustile_archive::{ArchiveInfo, PmTilesSink};
use rustile_core::{
    ColId, EXTENT, FeatureCollector, GeomKind, Profile, RenderedFeature, SourceFeature, TileCoord,
    Value,
};
use rustile_geom::{RenderOptions, WorldGeom, render};
use rustile_mlt::{TileEncoder, TileFormat};
use rustile_osm::NodeStoreKind;
use rustile_sort::{Backend, FeatureStore, Tile, Writer};
use tracing::info;

/// Settings of one build.
#[derive(Debug)]
pub(crate) struct BuildConfig {
    pub(crate) osm: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) format: TileFormat,
    pub(crate) mlt_shared_dict: bool,
    pub(crate) min_zoom: u8,
    pub(crate) max_zoom: u8,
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
}

/// Which tiles are written: those overlapping the bounds, and every tile up to an optional zoom.
pub(crate) struct Coverage {
    /// `[min_x, min_y, max_x, max_y]` in normalized Web Mercator.
    world: [f64; 4],
    everywhere_until: Option<u8>,
}

impl Coverage {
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
}

/// Inputs above this size use the dense node store.
const DENSE_NODES_ABOVE: u64 = 10 << 30;

/// Simplification tolerance, buffer and minimum feature size, in tile units
/// (1 px of a 256 px tile = 16 units at extent 4096).
const PX: f64 = EXTENT as f64 / 256.0;
const BUFFER: f64 = 4.0 * PX;
const TOLERANCE: f64 = 0.1 * PX;
const TOLERANCE_AT_MAX_ZOOM: f64 = 0.0625 * PX;
const MIN_SIZE_PX: f64 = 1.0;
const MIN_SIZE_PX_AT_MAX_ZOOM: f64 = 0.0625;

/// Tiles encoded per parallel batch, and the encoded feature bytes after which a batch is cut.
/// Up to three batches are alive at once: being read, queued, being encoded.
const TILE_BATCH: usize = 4096;
const BATCH_BYTES: usize = 64 << 20;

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
}

impl<P: Profile> Renderer<'_, P> {
    pub(crate) fn process(
        &self,
        source: &SourceFeature<'_>,
        geometry: &dyn Geometry,
        out: &mut Writer<'_>,
    ) {
        let mut collector = FeatureCollector::new(self.max_zoom);
        self.profile.process(source, &mut collector);
        // Geometry of each kind is built at most once per source feature.
        let mut built: [Option<Option<WorldGeom>>; 3] = [None, None, None];
        for (seq, feature) in collector.drain().enumerate() {
            let slot = match feature.kind {
                GeomKind::Point => 0,
                GeomKind::Line => 1,
                GeomKind::Polygon => 2,
            };
            let Some(geom) = built[slot].get_or_insert_with(|| geometry.build(feature.kind)) else {
                continue;
            };
            let source_key = (source.source_key() << 8) | (seq as u64 & 0xff);
            let mut attrs: Option<(usize, Attrs)> = None;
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
                    extent: EXTENT,
                    buffer: BUFFER,
                    tolerance: if at_max {
                        TOLERANCE_AT_MAX_ZOOM
                    } else {
                        TOLERANCE
                    },
                    min_size: min_size_px * PX,
                };
                render(geom, z, &opts, |tile, geom| {
                    out.add(
                        rustile_sort::pack_key(tile.tile_id(), feature.layer.0, feature.sort_key),
                        source_key,
                        &RenderedFeature {
                            tile,
                            layer: feature.layer,
                            geom,
                            attrs: z_attrs.clone(),
                        },
                    );
                });
            }
        }
    }
}

/// Reads the polygons of a shapefile source within `bounds` and renders them into `store`.
fn read_shape_source<P: Profile>(
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    name: &str,
    path: &std::path::Path,
    bounds: [f64; 4],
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
                ..SourceFeature::new(rustile_core::ElementKind::Shape, i as i64, &[], true)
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

/// Reads the Natural Earth shapefiles in `dir` and renders them into `store`.
fn read_natural_earth<P: Profile>(
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    dir: &std::path::Path,
) -> Result<()> {
    use rustile_sources::{Projection, ShapeGeom};
    let t = Instant::now();
    let before = store.len();
    for name in rustile_shortbread::natural_earth::SOURCES {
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
                    ..SourceFeature::new(rustile_core::ElementKind::Shape, i as i64, &tags, closed)
                };
                renderer.process(&source, &geometry, out);
            },
        );
    }
    info!(source = "natural_earth", features = store.len() - before, elapsed = ?t.elapsed(), "shapes");
    Ok(())
}

/// Runs a full build.
pub(crate) fn build(profile: &impl Profile, config: &BuildConfig) -> Result<()> {
    let started = Instant::now();
    let max_zoom = config.max_zoom.min(rustile_sort::MAX_ZOOM);
    let renderer = Renderer {
        profile,
        min_zoom: config.min_zoom,
        max_zoom,
    };

    let tmp = config.tmp_dir.clone().unwrap_or_else(|| {
        let mut name = config.output.as_os_str().to_owned();
        name.push(".tmp");
        PathBuf::from(name)
    });
    let store = FeatureStore::create(&tmp, config.store)
        .with_context(|| format!("creating the feature store in {}", tmp.display()))?;

    let header_bounds = rustile_osm::header_bounds(&config.osm)
        .with_context(|| format!("reading the header of {}", config.osm.display()))?;
    let node_store = node_store_kind(config, &tmp)?;
    let node_bounds = crate::osm_source::read(
        &config.osm,
        &renderer,
        &store,
        &node_store,
        &tmp.join("osm"),
    )?;
    let bounds = config
        .bounds
        .or(header_bounds)
        .or(node_bounds)
        .unwrap_or([-180.0, -85.0, 180.0, 85.0]);
    for (name, path) in [
        (
            "simplified_water_polygons",
            &config.simplified_water_polygons,
        ),
        ("water_polygons", &config.water_polygons),
    ] {
        if let Some(path) = path {
            read_shape_source(&renderer, &store, name, path, bounds)?;
        }
    }
    if let Some(dir) = &config.natural_earth {
        read_natural_earth(&renderer, &store, dir)?;
    }
    // Natural Earth covers the whole world at low zooms, so tiles there are kept everywhere and
    // clients may ask for any tile.
    let coverage = Coverage::new(
        bounds,
        config
            .natural_earth
            .is_some()
            .then_some(rustile_shortbread::natural_earth::MAX_ZOOM),
    );
    let archive_bounds = if config.natural_earth.is_some() {
        [-180.0, -85.051_128, 180.0, 85.051_128]
    } else {
        bounds
    };
    info!(
        features = store.len(),
        disk_mib = store.disk_space() / 1_048_576,
        elapsed = ?started.elapsed(),
        "rendered"
    );

    let t = Instant::now();
    let mut sink = PmTilesSink::create(
        &config.output,
        &ArchiveInfo {
            name: profile.name(),
            mlt: matches!(config.format, TileFormat::Mlt(_)),
            min_zoom: config.min_zoom,
            max_zoom,
            bounds: archive_bounds,
            center: [
                f64::midpoint(bounds[0], bounds[2]),
                f64::midpoint(bounds[1], bounds[3]),
            ],
            layers: profile.layers(),
        },
    )
    .with_context(|| format!("creating {}", config.output.display()))?;
    let encoder = TileEncoder::new(profile.layers(), config.format, EXTENT)
        .with_shared_dict(config.mlt_shared_dict);
    let (tile_count, bytes) =
        encode_tiles(profile, max_zoom, &coverage, &store, &encoder, &mut sink)?;
    sink.finish()?;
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

/// Picks the node store layout: as configured, else dense for inputs above
/// [`DENSE_NODES_ABOVE`].
fn node_store_kind(config: &BuildConfig, tmp: &std::path::Path) -> Result<NodeStoreKind> {
    let layout = match config.nodes {
        Some(layout) => layout,
        None if std::fs::metadata(&config.osm)?.len() > DENSE_NODES_ABOVE => NodeLayout::Dense,
        None => NodeLayout::Sorted,
    };
    info!(?layout, "node store");
    Ok(match layout {
        NodeLayout::Sorted => NodeStoreKind::Sorted,
        NodeLayout::Dense => NodeStoreKind::Dense(tmp.join("nodes")),
    })
}

/// Merges (see `Profile::merge`) and encodes every tile of `store` into `sink`. Returns the tile
/// count and encoded bytes.
///
/// A reader thread merges the sorted features into batches of tiles while the rayon pool
/// decodes and encodes the previous batch; batches are written in order.
fn encode_tiles(
    profile: &impl Profile,
    max_zoom: u8,
    coverage: &Coverage,
    store: &FeatureStore,
    encoder: &TileEncoder<'_>,
    sink: &mut PmTilesSink,
) -> Result<(usize, usize)> {
    let mut bytes = 0usize;
    let mut tile_count = 0usize;
    std::thread::scope(|scope| -> Result<()> {
        let (send, batches) = std::sync::mpsc::sync_channel::<Result<Vec<Tile>>>(1);
        scope.spawn(|| {
            let send = send;
            let mut tiles = match store.tiles() {
                Ok(tiles) => tiles,
                Err(e) => {
                    let _ = send.send(Err(e.into()));
                    return;
                }
            };
            loop {
                let mut batch = Vec::with_capacity(TILE_BATCH);
                let mut batch_bytes = 0usize;
                while batch.len() < TILE_BATCH && batch_bytes < BATCH_BYTES {
                    match tiles.next() {
                        Some(Ok(tile)) => {
                            batch_bytes += tile.bytes();
                            batch.push(tile);
                        }
                        Some(Err(e)) => {
                            let _ = send.send(Err(e.into()));
                            return;
                        }
                        None => break,
                    }
                }
                // Stop when the batch is empty or the receiver gave up after an error.
                if batch.is_empty() || send.send(Ok(batch)).is_err() {
                    return;
                }
            }
        });
        for batch in batches {
            let batch = batch?;
            let encoded: Vec<(TileCoord, Vec<u8>)> = batch
                .par_iter()
                .filter_map(|tile| {
                    let features = match tile
                        .features()
                        .map(rustile_core::decode_feature)
                        .collect::<Result<Vec<_>, _>>()
                    {
                        Ok(features) => features,
                        Err(e) => return Some(Err(e.into())),
                    };
                    let tile = features[0].tile;
                    // Features reaching past the bounds (a ferry route out to sea) do not get
                    // tiles there.
                    if !coverage.contains(tile) {
                        return None;
                    }
                    // The max zoom keeps finer detail for overzooming, as in rendering.
                    let (min_px, max_tolerance_px) = if tile.z == max_zoom {
                        (MIN_SIZE_PX_AT_MAX_ZOOM, TOLERANCE_AT_MAX_ZOOM / PX)
                    } else {
                        (MIN_SIZE_PX, f64::INFINITY)
                    };
                    let features = crate::merge::merge_tile(features, min_px * PX, |l| {
                        profile
                            .merge(l, tile.z)
                            .map(|px| px.min(max_tolerance_px) * PX)
                    });
                    Some(
                        encoder
                            .encode(&features)
                            .map(|data| (tile, data))
                            .map_err(Into::into),
                    )
                })
                .collect::<Result<_>>()?;
            tile_count += encoded.len();
            for (tile, data) in encoded {
                bytes += data.len();
                sink.add(tile, &data)?;
            }
        }
        Ok(())
    })?;
    Ok((tile_count, bytes))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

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
                output: output.clone(),
                format,
                mlt_shared_dict: false,
                min_zoom: 0,
                max_zoom: 14,
                water_polygons: None,
                simplified_water_polygons: None,
                bounds: None,
                tmp_dir: None,
                store: Backend::Spill { budget: 1 << 20 },
                nodes: None,
                natural_earth: None,
            };
            build(&Shortbread::default(), &config).unwrap();
            layers.push(crate::inspect::inspect(&output).unwrap().layers);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(layers[0], layers[1]);
        assert!(layers[0]["streets"] > 100); // merged at every zoom
        assert!(layers[0]["buildings"] > 1000);
    }
}
