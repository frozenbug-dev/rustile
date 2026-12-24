//! `--land-cover`: copies the `VersaTiles` land cover archive into the `land_cover` layer.
//!
//! The input is already a tile pyramid, generalised per zoom from ESA `WorldCover` rasters, so its
//! polygons do not go through the profile: each tile fills the same tile of the build. An archive
//! that stops early (the world to z8 is a tenth of the full download) fills the zooms below it
//! by cutting up its deepest tiles, since clients do not overzoom one layer on its own.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use rustile_archive::{ArchiveSummary, TileFormat, for_each_tile_in, summarize};
use rustile_core::{EXTENT, RenderedFeature, TileCoord, Value};
use rustile_geom::{Polygon, RenderOptions, WorldGeom, render};
use rustile_mlt::mlt_core::{PropValue, TileLayer, geo_types, mvt};
use rustile_shortbread::{LAND_COVER_MAX_ZOOM, land_cover};
use rustile_sort::{FeatureStore, Writer};
use tracing::info;

use crate::pipeline::{BUFFER, Coverage};

/// The layer of the input archive, and its column.
const INPUT_LAYER: &str = "landcover";
const INPUT_KIND: &str = "kind";

/// Tiles, and their bytes, converted per parallel batch.
const BATCH_TILES: usize = 4096;
const BATCH_BYTES: usize = 64 << 20;

/// Checks that `path` is a land cover archive this can read.
pub(crate) fn check(path: &Path) -> Result<ArchiveSummary> {
    let summary = summarize(path)?;
    ensure!(
        summary.format == TileFormat::Mvt,
        "{}: expected MVT tiles, found MLT",
        path.display()
    );
    ensure!(
        summary.layers.iter().any(|l| l == INPUT_LAYER),
        "{}: no `{INPUT_LAYER}` layer (run `mise run data:land-cover`)",
        path.display()
    );
    Ok(summary)
}

/// Zooms to write, already within the build's own range.
#[derive(Debug, Clone, Copy)]
struct Zooms {
    min: u8,
    max: u8,
    /// The deepest zoom of the input.
    input_max: u8,
}

impl Zooms {
    /// The zooms filled from an input tile of zoom `z`: its own, and for the deepest input
    /// tiles everything below. Empty when none is wanted.
    fn filled_from(self, z: u8) -> std::ops::RangeInclusive<u8> {
        let last = if z == self.input_max {
            LAND_COVER_MAX_ZOOM.max(z)
        } else {
            z
        };
        z.max(self.min)..=last.min(self.max)
    }
}

/// Adds the land cover in `path` to `store`, for the tiles of `coverage` between `min_zoom` and
/// `max_zoom`.
pub(crate) fn read(
    path: &Path,
    store: &FeatureStore,
    coverage: &Coverage,
    min_zoom: u8,
    max_zoom: u8,
) -> Result<()> {
    let started = Instant::now();
    let before = store.len();
    let zooms = Zooms {
        min: min_zoom,
        max: max_zoom.min(LAND_COVER_MAX_ZOOM),
        input_max: check(path)?.max_zoom,
    };
    let flush = |batch: &mut Vec<(TileCoord, Vec<u8>)>| -> Result<()> {
        batch.par_drain(..).try_for_each_init(
            || store.writer(),
            |out, (tile, data)| {
                let layers = mvt::mvt_to_tile_layers(&data).with_context(|| {
                    format!("decoding land cover tile {}/{}/{}", tile.z, tile.x, tile.y)
                })?;
                for layer in layers.iter().filter(|l| l.name() == INPUT_LAYER) {
                    convert(tile, layer, zooms, coverage, out);
                }
                Ok(())
            },
        )
    };
    let mut tiles = 0usize;
    let mut batch = Vec::new();
    let mut bytes = 0;
    for_each_tile_in(
        path,
        |tile| !zooms.filled_from(tile.z).is_empty() && coverage.contains(tile),
        |_, tile, data| {
            tiles += 1;
            bytes += data.len();
            batch.push((tile, data.to_vec()));
            if batch.len() >= BATCH_TILES || bytes >= BATCH_BYTES {
                bytes = 0;
                flush(&mut batch)?;
            }
            Ok(())
        },
    )
    .and_then(|()| flush(&mut batch))
    .with_context(|| format!("reading land cover from {}", path.display()))?;
    info!(source = "land_cover", tiles, features = store.len() - before, elapsed = ?started.elapsed(), "tiles");
    Ok(())
}

/// Writes the polygons of one input tile to every tile it fills.
fn convert(
    tile: TileCoord,
    layer: &TileLayer,
    zooms: Zooms,
    coverage: &Coverage,
    out: &mut Writer<'_>,
) {
    let Some(kind_column) = layer.property_names().iter().position(|n| n == INPUT_KIND) else {
        return;
    };
    // Input tile units to world coordinates; exact for power of two extents.
    let scale = 1.0 / (f64::from(1u32 << tile.z) * f64::from(layer.extent().get()));
    let origin = [tile.x, tile.y].map(|t| f64::from(t) / f64::from(1u32 << tile.z));
    // The input is simplified for its zoom, and its size filter has run.
    let opts = RenderOptions {
        extent: EXTENT,
        buffer: BUFFER,
        tolerance: 0.0,
        min_size: 0.0,
    };
    for (index, feature) in layer.features().iter().enumerate() {
        let Some(PropValue::Str(Some(kind))) = feature.properties().get(kind_column) else {
            continue;
        };
        let polygons = world_polygons(feature.geometry(), origin, scale);
        if polygons.is_empty() {
            continue;
        }
        let attrs: Arc<[_]> = Arc::new([(land_cover::KIND, Value::Str(kind.as_str().into()))]);
        let geom = WorldGeom::Polygons(polygons);
        for z in zooms.filled_from(tile.z) {
            render(&geom, z, &opts, |target, geom| {
                // The input's own buffer reaches into the neighbours, which bring their own copy.
                let shift = z - tile.z;
                let inside = target.x >> shift == tile.x && target.y >> shift == tile.y;
                if inside && coverage.contains(target) {
                    // A tile is filled from one input tile, so the index orders its features.
                    out.add(
                        rustile_sort::pack_key(target.tile_id(), land_cover::ID.0, 0),
                        index as u64,
                        &RenderedFeature {
                            tile: target,
                            layer: land_cover::ID,
                            geom,
                            attrs: attrs.clone(),
                        },
                    );
                }
            });
        }
    }
}

/// The polygons of a decoded feature in world coordinates.
fn world_polygons(
    geometry: &geo_types::Geometry<i32>,
    origin: [f64; 2],
    scale: f64,
) -> Vec<Polygon> {
    let ring = |ring: &geo_types::LineString<i32>| {
        ring.0
            .iter()
            .map(|c| {
                [
                    origin[0] + f64::from(c.x) * scale,
                    origin[1] + f64::from(c.y) * scale,
                ]
            })
            .collect()
    };
    let polygon = |p: &geo_types::Polygon<i32>| {
        std::iter::once(p.exterior())
            .chain(p.interiors())
            .map(ring)
            .collect()
    };
    match geometry {
        geo_types::Geometry::Polygon(p) => vec![polygon(p)],
        geo_types::Geometry::MultiPolygon(p) => p.0.iter().map(polygon).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepest_input_tiles_fill_the_zooms_below() {
        let zooms = Zooms {
            min: 2,
            max: LAND_COVER_MAX_ZOOM,
            input_max: 8,
        };
        assert!(zooms.filled_from(1).is_empty());
        assert_eq!(zooms.filled_from(7), 7..=7);
        assert_eq!(zooms.filled_from(8), 8..=10);
        // Starting below the input still reads its deepest tiles, and only those.
        let deep = Zooms { min: 9, ..zooms };
        assert!(deep.filled_from(7).is_empty());
        assert_eq!(deep.filled_from(8), 9..=10);
        // The full archive needs no overzooming.
        let full = Zooms {
            input_max: 10,
            ..zooms
        };
        assert_eq!(full.filled_from(8), 8..=8);
        assert_eq!(full.filled_from(10), 10..=10);
    }

    /// A `z0` input with one forest over the western hemisphere and its own buffer.
    fn write_input(path: &Path, layer: &'static str) {
        use rustile_core::{ColId, ColumnDef, ColumnType, LayerId, LayerSchema, TileGeom};
        const COLUMNS: &[ColumnDef] = &[ColumnDef::new("kind", ColumnType::Str)];
        let layers = [LayerSchema {
            min_zoom: 0,
            extent: EXTENT,
            name: layer,
            columns: COLUMNS,
        }];
        let info = rustile_archive::ArchiveInfo {
            name: "cover",
            mlt: false,
            min_zoom: 0,
            max_zoom: 0,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: [0.0, 0.0],
            layers: &layers,
            attribution: None,
        };
        let tile = TileCoord::new(0, 0, 0);
        let feature = RenderedFeature {
            tile,
            layer: LayerId(0),
            geom: TileGeom::Polygons(vec![vec![vec![
                [-96, -96],
                [2048, -96],
                [2048, 4192],
                [-96, 4192],
            ]]]),
            attrs: Arc::new([(ColId(0), Value::Str("forest".into()))]),
        };
        let encoder = rustile_mlt::TileEncoder::new(&layers, rustile_mlt::TileFormat::Mvt);
        let mut sink = rustile_archive::TileSink::create(path, &info).unwrap();
        sink.add(tile, &encoder.encode(&[feature]).unwrap())
            .unwrap();
        sink.finish().unwrap();
    }

    #[test]
    fn copies_and_overzooms_tiles_within_the_coverage() {
        use rustile_core::TileGeom;
        let dir = std::env::temp_dir().join(format!("rustile-cover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("cover.pmtiles");
        write_input(&input, INPUT_LAYER);
        let store = FeatureStore::create(
            &dir.join("store"),
            rustile_sort::Backend::Spill { budget: 1 << 20 },
        )
        .unwrap();
        // The north-western quarter of the world.
        let coverage = Coverage::new([-179.0, 1.0, -1.0, 80.0], None);
        read(&input, &store, &coverage, 0, 1).unwrap();
        let mut got: Vec<RenderedFeature> = Vec::new();
        for part in store.parts().unwrap() {
            for tile in part.unwrap().load().unwrap().tiles() {
                got.extend(
                    tile.features()
                        .map(|f| rustile_core::decode_feature(f).unwrap()),
                );
            }
        }
        let tiles: Vec<TileCoord> = got.iter().map(|f| f.tile).collect();
        assert_eq!(tiles, [TileCoord::new(0, 0, 0), TileCoord::new(1, 0, 0)]);
        // The input's buffer stays where the world ends and there is no neighbour to cut it for;
        // elsewhere it is clipped to ours, which is narrower.
        for (feature, x) in got.iter().zip([(-96, 2048), (-64, 4096)]) {
            assert_eq!(feature.layer, land_cover::ID);
            assert_eq!(feature.attrs[0].1, Value::Str("forest".into()));
            let TileGeom::Polygons(polygons) = &feature.geom else {
                panic!("not a polygon");
            };
            let xs = polygons[0][0].iter().map(|p| p[0]);
            assert_eq!((xs.clone().min(), xs.max()), (Some(x.0), Some(x.1)));
        }
        drop(store);

        let other = dir.join("other.pmtiles");
        write_input(&other, "water");
        let error = check(&other).unwrap_err().to_string();
        assert!(error.contains("no `landcover` layer"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
