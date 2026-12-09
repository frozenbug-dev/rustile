//! Tile archive writers (`PMTiles`, later `MBTiles`).

use std::fs::File;
use std::path::Path;

use pmtiles::{Compression, PmTilesStreamWriter, PmTilesWriter, TileType};
use rustile_core::{ColumnType, LayerSchema, TileCoord};

pub use pmtiles::PmtError;

/// Archive-wide information.
#[derive(Debug, Clone)]
pub struct ArchiveInfo<'a> {
    pub name: &'a str,
    pub mlt: bool,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// `[min_lon, min_lat, max_lon, max_lat]`: where clients may request tiles.
    pub bounds: [f64; 4],
    /// `[lon, lat]` to open the map at.
    pub center: [f64; 2],
    pub layers: &'a [LayerSchema],
}

/// Writes tiles to a `PMTiles` v3 archive. Tiles must be added in tile-id order.
pub struct PmTilesSink {
    writer: PmTilesStreamWriter<File>,
}

impl std::fmt::Debug for PmTilesSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PmTilesSink").finish_non_exhaustive()
    }
}

impl PmTilesSink {
    pub fn create(path: &Path, info: &ArchiveInfo<'_>) -> Result<Self, PmtError> {
        let [min_lon, min_lat, max_lon, max_lat] = info.bounds;
        let tile_type = if info.mlt {
            TileType::Mlt
        } else {
            TileType::Mvt
        };
        // MLT is compressed internally and stored as is (servers such as Martin reject gzipped
        // MLT); MVT tiles are gzipped.
        let compression = if info.mlt {
            Compression::None
        } else {
            Compression::Gzip
        };
        let writer = PmTilesWriter::new(tile_type)
            .tile_compression(compression)
            .min_zoom(info.min_zoom)
            .max_zoom(info.max_zoom)
            .bounds(min_lon, min_lat, max_lon, max_lat)
            .center(info.center[0], info.center[1])
            .center_zoom(info.max_zoom.min(12))
            .metadata(metadata(info))
            .create(File::create(path)?)?;
        Ok(Self { writer })
    }

    /// Adds an uncompressed tile; the writer compresses it as needed and stores identical tiles once.
    pub fn add(&mut self, tile: TileCoord, data: &[u8]) -> Result<(), PmtError> {
        self.writer
            .add_tile(pmtiles::TileCoord::new(tile.z, tile.x, tile.y)?, data)
    }

    pub fn finish(self) -> Result<(), PmtError> {
        self.writer.finalize()
    }
}

/// `TileJSON`-style metadata with `vector_layers`.
fn metadata(info: &ArchiveInfo<'_>) -> String {
    let layers: Vec<_> = info
        .layers
        .iter()
        .map(|layer| {
            let fields: serde_json::Map<String, serde_json::Value> = layer
                .columns
                .iter()
                .map(|c| {
                    let ty = match c.ty {
                        ColumnType::Bool => "Boolean",
                        ColumnType::I32 | ColumnType::I64 | ColumnType::F64 => "Number",
                        ColumnType::Str => "String",
                    };
                    (c.name.to_owned(), ty.into())
                })
                .collect();
            serde_json::json!({
                "id": layer.name,
                "fields": fields,
                "minzoom": info.min_zoom,
                "maxzoom": info.max_zoom,
            })
        })
        .collect();
    serde_json::json!({
        "name": info.name,
        "format": if info.mlt { "mlt" } else { "pbf" },
        "generator": concat!("rustile ", env!("CARGO_PKG_VERSION")),
        "vector_layers": layers,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_ids_agree_with_pmtiles() {
        for (z, x, y) in [(0, 0, 0), (3, 5, 2), (12, 3423, 1763), (14, 8530, 5975)] {
            let ours = TileCoord::new(z, x, y).tile_id();
            let theirs = pmtiles::TileId::from(pmtiles::TileCoord::new(z, x, y).unwrap()).value();
            assert_eq!(ours, theirs, "{z}/{x}/{y}");
        }
    }
}
