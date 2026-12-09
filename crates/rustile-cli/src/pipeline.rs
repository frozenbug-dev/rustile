//! The build pipeline: read → profile → render → sort → encode → write.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;
use rustile_archive::{ArchiveInfo, PmTilesSink};
use rustile_core::{
    ColId, EXTENT, ElementKind, FeatureCollector, GeomKind, Profile, RenderedFeature,
    SourceFeature, TileCoord, Value, lon_lat_to_world,
};
use rustile_geom::{RenderOptions, WorldGeom, render};
use rustile_mlt::{TileEncoder, TileFormat};
use rustile_osm::{NodeStore, OsmElement, OsmGeometry, read_nodes, read_ways};
use rustile_sort::Entry;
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
}

/// Simplification tolerance and buffer, in tile units (1 px = 16 units at extent 4096).
const PX: f64 = EXTENT as f64 / 256.0;
const BUFFER: f64 = 4.0 * PX;
const TOLERANCE: f64 = 0.1 * PX;
const TOLERANCE_AT_MAX_ZOOM: f64 = 0.0625 * PX;

type Entries = Vec<Entry<RenderedFeature>>;
type Attrs = Arc<[(ColId, Value)]>;

struct Renderer<'p, P> {
    profile: &'p P,
    min_zoom: u8,
    max_zoom: u8,
}

impl<P: Profile> Renderer<'_, P> {
    fn process(
        &self,
        source: &SourceFeature<'_>,
        geometry: impl Fn(GeomKind) -> Option<WorldGeom>,
        out: &mut Entries,
    ) {
        let mut collector = FeatureCollector::new(self.max_zoom);
        self.profile.process(source, &mut collector);
        for (seq, feature) in collector.drain().enumerate() {
            let Some(geom) = geometry(feature.kind) else {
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
                let opts = RenderOptions {
                    extent: EXTENT,
                    buffer: BUFFER,
                    tolerance: if z == self.max_zoom {
                        TOLERANCE_AT_MAX_ZOOM
                    } else {
                        TOLERANCE
                    },
                };
                render(&geom, z, &opts, |tile, geom| {
                    out.push(Entry {
                        key: rustile_sort::pack_key(
                            tile.tile_id(),
                            feature.layer.0,
                            feature.sort_key,
                        ),
                        source: source_key,
                        item: RenderedFeature {
                            tile,
                            layer: feature.layer,
                            geom,
                            attrs: z_attrs.clone(),
                        },
                    });
                });
            }
        }
    }

    fn process_node(&self, node: &OsmElement<'_>, out: &mut Entries) {
        let OsmGeometry::Node { lon, lat } = node.geometry else {
            return;
        };
        let source = SourceFeature {
            kind: ElementKind::Node,
            id: node.id,
            tags: node.tags,
            closed: false,
        };
        let point = lon_lat_to_world(lon, lat);
        self.process(
            &source,
            |kind| (kind == GeomKind::Point).then_some(WorldGeom::Point(point)),
            out,
        );
    }

    fn process_way(&self, way: &OsmElement<'_>, store: &NodeStore, out: &mut Entries) {
        let OsmGeometry::Way { refs } = way.geometry else {
            return;
        };
        let closed = refs.len() >= 4 && refs.first() == refs.last();
        let source = SourceFeature {
            kind: ElementKind::Way,
            id: way.id,
            tags: way.tags,
            closed,
        };
        let points = || -> Vec<_> { refs.iter().filter_map(|id| store.get(*id)).collect() };
        self.process(
            &source,
            |kind| match kind {
                GeomKind::Line => Some(points()).filter(|p| p.len() >= 2).map(WorldGeom::Line),
                GeomKind::Polygon if closed => Some(points())
                    .filter(|p| p.len() >= 4)
                    .map(|ring| WorldGeom::Polygon(vec![ring])),
                // Points from ways (label points, POIs of areas) come in M2.
                GeomKind::Polygon | GeomKind::Point => None,
            },
            out,
        );
    }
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

    let t = Instant::now();
    let (store, mut entries) = read_nodes(&config.osm, |n, out| renderer.process_node(n, out))
        .with_context(|| format!("reading nodes from {}", config.osm.display()))?;
    info!(nodes = store.len(), features = entries.len(), elapsed = ?t.elapsed(), "pass 1: nodes");

    let t = Instant::now();
    let ways = read_ways(&config.osm, |w, out| renderer.process_way(w, &store, out))
        .with_context(|| format!("reading ways from {}", config.osm.display()))?;
    info!(features = ways.len(), elapsed = ?t.elapsed(), "pass 2: ways");
    entries.extend(ways);

    let t = Instant::now();
    rustile_sort::sort(&mut entries);
    let features: Vec<RenderedFeature> = entries.into_iter().map(|e| e.item).collect();
    let tiles: Vec<&[RenderedFeature]> = features.chunk_by(|a, b| a.tile == b.tile).collect();
    info!(features = features.len(), tiles = tiles.len(), elapsed = ?t.elapsed(), "sorted");

    let t = Instant::now();
    let bounds = store.bounds().unwrap_or([-180.0, -85.0, 180.0, 85.0]);
    drop(store);
    let mut sink = PmTilesSink::create(
        &config.output,
        &ArchiveInfo {
            name: profile.name(),
            mlt: matches!(config.format, TileFormat::Mlt(_)),
            min_zoom: config.min_zoom,
            max_zoom,
            bounds,
            layers: profile.layers(),
        },
    )
    .with_context(|| format!("creating {}", config.output.display()))?;
    let encoder = TileEncoder::new(profile.layers(), config.format, EXTENT)
        .with_shared_dict(config.mlt_shared_dict);
    let mut bytes = 0usize;
    for batch in tiles.chunks(8192) {
        let encoded: Vec<(TileCoord, Vec<u8>)> = batch
            .par_iter()
            .map(|features| Ok((features[0].tile, encoder.encode(features)?)))
            .collect::<Result<_, rustile_mlt::MltError>>()?;
        for (tile, data) in encoded {
            bytes += data.len();
            sink.add(tile, &data)?;
        }
    }
    sink.finish()?;
    info!(
        tiles = tiles.len(),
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

#[cfg(test)]
mod tests {
    use std::path::Path;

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
            };
            build(&Shortbread, &config).unwrap();
            layers.push(crate::inspect::inspect(&output).unwrap().layers);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(layers[0], layers[1]);
        assert!(layers[0]["streets"] > 1000);
        assert!(layers[0]["buildings"] > 1000);
    }
}
