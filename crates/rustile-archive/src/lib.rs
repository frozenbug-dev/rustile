//! Tile archives, `PMTiles` and `MBTiles`, chosen by the file's extension: writers and a reader
//! of every tile.
//!
//! Both are written to `<path>.part` and renamed when complete, so a server watching the
//! directory (Martin) never opens a half-written archive.

pub mod mbtiles;
pub mod read;

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use pmtiles::{Compression, PmTilesStreamWriter, PmTilesWriter, TileType};
use rustile_core::{ColumnType, LayerSchema, TileCoord};

pub use mbtiles::MbTilesSink;
pub use read::{ArchiveSummary, TileFormat, for_each_tile, for_each_tile_in, summarize};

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
    /// Credits to show on the map, as HTML.
    pub attribution: Option<&'a str>,
}

impl ArchiveInfo<'_> {
    /// The zoom to open the map at.
    fn center_zoom(&self) -> u8 {
        12.clamp(self.min_zoom, self.max_zoom)
    }

    /// The `format` metadata value.
    fn format(&self) -> &'static str {
        if self.mlt { "mlt" } else { "pbf" }
    }
}

/// The archive formats rustile writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    /// One file indexed for HTTP range requests.
    PmTiles,
    /// SQLite, in the deduplicated layout Martin reads.
    MbTiles,
}

impl ArchiveFormat {
    /// The format named by the extension of `path`: `.pmtiles` or `.mbtiles`.
    pub fn of(path: &Path) -> Result<Self> {
        match path.extension().and_then(|e| e.to_str()) {
            Some("pmtiles") => Ok(Self::PmTiles),
            Some("mbtiles") => Ok(Self::MbTiles),
            _ => bail!(
                "{}: the archive must end in .pmtiles or .mbtiles",
                path.display()
            ),
        }
    }
}

/// Writes tiles to the archive format of the output path. Tiles must be added in tile-id order.
#[derive(Debug)]
pub enum TileSink {
    PmTiles(PmTilesSink),
    MbTiles(MbTilesSink),
}

impl TileSink {
    pub fn create(path: &Path, info: &ArchiveInfo<'_>) -> Result<Self> {
        Ok(match ArchiveFormat::of(path)? {
            ArchiveFormat::PmTiles => Self::PmTiles(PmTilesSink::create(path, info)?),
            ArchiveFormat::MbTiles => Self::MbTiles(MbTilesSink::create(path, info)?),
        })
    }

    /// Adds an uncompressed tile; the archive compresses it as needed and stores identical
    /// tiles once.
    pub fn add(&mut self, tile: TileCoord, data: &[u8]) -> Result<()> {
        match self {
            Self::PmTiles(sink) => sink.add(tile, data),
            Self::MbTiles(sink) => sink.add(tile, data),
        }
    }

    pub fn finish(self) -> Result<()> {
        match self {
            Self::PmTiles(sink) => sink.finish(),
            Self::MbTiles(sink) => sink.finish(),
        }
    }
}

/// `<path>.part`: where an archive is written until it is complete.
fn part_path(path: &Path) -> PathBuf {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

/// Writes tiles to a `PMTiles` v3 archive. Tiles must be added in tile-id order.
pub struct PmTilesSink {
    writer: PmTilesStreamWriter<File>,
    path: PathBuf,
    part: PathBuf,
}

impl std::fmt::Debug for PmTilesSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PmTilesSink").finish_non_exhaustive()
    }
}

impl PmTilesSink {
    pub fn create(path: &Path, info: &ArchiveInfo<'_>) -> Result<Self> {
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
        let part = part_path(path);
        let file = File::create(&part).with_context(|| format!("creating {}", part.display()))?;
        let writer = PmTilesWriter::new(tile_type)
            .tile_compression(compression)
            .min_zoom(info.min_zoom)
            .max_zoom(info.max_zoom)
            .bounds(min_lon, min_lat, max_lon, max_lat)
            .center(info.center[0], info.center[1])
            .center_zoom(info.center_zoom())
            .metadata(tilejson(info).to_string())
            .create(file)?;
        Ok(Self {
            writer,
            path: path.to_path_buf(),
            part,
        })
    }

    /// Adds an uncompressed tile; the writer compresses it as needed and stores identical tiles once.
    pub fn add(&mut self, tile: TileCoord, data: &[u8]) -> Result<()> {
        self.writer
            .add_tile(pmtiles::TileCoord::new(tile.z, tile.x, tile.y)?, data)?;
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        self.writer.finalize()?;
        std::fs::rename(&self.part, &self.path)
            .with_context(|| format!("renaming {}", self.part.display()))
    }
}

/// `TileJSON`-style metadata with `vector_layers`.
fn tilejson(info: &ArchiveInfo<'_>) -> serde_json::Value {
    let mut json = serde_json::json!({
        "name": info.name,
        "format": info.format(),
        "generator": generator(),
        "vector_layers": vector_layers(info),
    });
    if let Some(attribution) = info.attribution {
        json["attribution"] = attribution.into();
    }
    json
}

const fn generator() -> &'static str {
    concat!("rustile ", env!("CARGO_PKG_VERSION"))
}

fn vector_layers(info: &ArchiveInfo<'_>) -> serde_json::Value {
    info.layers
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
                "minzoom": layer.min_zoom.clamp(info.min_zoom, info.max_zoom),
                "maxzoom": info.max_zoom,
            })
        })
        .collect()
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

    #[test]
    fn format_from_extension() {
        assert_eq!(
            ArchiveFormat::of(Path::new("a/b.pmtiles")).unwrap(),
            ArchiveFormat::PmTiles
        );
        assert_eq!(
            ArchiveFormat::of(Path::new("b.mbtiles")).unwrap(),
            ArchiveFormat::MbTiles
        );
        assert!(ArchiveFormat::of(Path::new("b.zip")).is_err());
    }
}
