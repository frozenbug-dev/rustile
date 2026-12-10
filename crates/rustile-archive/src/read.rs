//! Reading every tile of an archive, `PMTiles` or `MBTiles`, for `inspect` and `diff`.

use std::io::Read as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use pmtiles::{PmTilesReader, TileType};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use rustile_core::TileCoord;

use crate::ArchiveFormat;

/// How the tiles of an archive are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileFormat {
    Mvt,
    Mlt,
}

/// Calls `f` with every tile of the archive at `path`: its format, coordinates and
/// uncompressed bytes. `PMTiles` tiles come in tile id order; `MBTiles` tiles in no particular
/// order.
pub fn for_each_tile(
    path: &Path,
    f: impl FnMut(TileFormat, TileCoord, &[u8]) -> Result<()>,
) -> Result<()> {
    match ArchiveFormat::of(path)? {
        ArchiveFormat::PmTiles => pmtiles_tiles(path, f),
        ArchiveFormat::MbTiles => mbtiles_tiles(path, f),
    }
}

fn pmtiles_tiles(
    path: &Path,
    mut f: impl FnMut(TileFormat, TileCoord, &[u8]) -> Result<()>,
) -> Result<()> {
    let reader = PmTilesReader::new_with_path(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let format = match reader.get_header().tile_type {
        TileType::Mvt => TileFormat::Mvt,
        TileType::Mlt => TileFormat::Mlt,
        other => bail!("{}: unsupported tile type {other:?}", path.display()),
    };
    for entry in reader.entries() {
        let entry = entry?;
        for id in entry.iter_coords() {
            let coord = TileCoord::from_tile_id(id.value());
            let data = reader
                .get_tile_decompressed(id)?
                .with_context(|| format!("missing tile {}/{}/{}", coord.z, coord.x, coord.y))?;
            f(format, coord, &data)?;
        }
    }
    Ok(())
}

/// Reads the `tiles` table or view that every `MBTiles` layout has, so archives of other
/// writers (Planetiler, Martin) work too.
fn mbtiles_tiles(
    path: &Path,
    mut f: impl FnMut(TileFormat, TileCoord, &[u8]) -> Result<()>,
) -> Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", path.display()))?;
    let format: Option<String> = conn
        .query_row(
            "SELECT value FROM metadata WHERE name = 'format'",
            [],
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("{}: not an MBTiles archive", path.display()))?;
    let format = match format.as_deref() {
        Some("pbf" | "mvt") => TileFormat::Mvt,
        Some("mlt") => TileFormat::Mlt,
        other => bail!("{}: unsupported tile format {other:?}", path.display()),
    };
    let mut stmt =
        conn.prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles")?;
    let mut rows = stmt.query([])?;
    let mut buf = Vec::new();
    while let Some(row) = rows.next()? {
        let z: u8 = row.get(0)?;
        let x: u32 = row.get(1)?;
        let tms_row: u32 = row.get(2)?;
        let coord = TileCoord::new(z, x, (1u32 << z) - 1 - tms_row);
        let data = row.get_ref(3)?.as_blob()?;
        // MVT in MBTiles is gzipped; MLT is compressed internally.
        let data = if data.starts_with(&[0x1f, 0x8b]) {
            buf.clear();
            flate2::read::GzDecoder::new(data)
                .read_to_end(&mut buf)
                .with_context(|| format!("decompressing tile {z}/{x}/{}", coord.y))?;
            &buf[..]
        } else {
            data
        };
        f(format, coord, data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArchiveInfo, TileSink};

    #[test]
    fn reads_back_both_formats() {
        let dir = std::env::temp_dir().join(format!("rustile-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tiles = [
            (TileCoord::new(0, 0, 0), b"zero".to_vec()),
            (TileCoord::new(2, 1, 3), b"two".to_vec()),
            (TileCoord::new(2, 3, 0), b"two".to_vec()),
        ];
        for (name, mlt) in [
            ("a.pmtiles", false),
            ("a.mbtiles", false),
            ("b.mbtiles", true),
        ] {
            let path = dir.join(name);
            let info = ArchiveInfo {
                name: "t",
                mlt,
                min_zoom: 0,
                max_zoom: 2,
                bounds: [-180.0, -85.0, 180.0, 85.0],
                center: [0.0, 0.0],
                layers: &[],
            };
            let mut sink = TileSink::create(&path, &info).unwrap();
            let mut sorted = tiles.clone();
            sorted.sort_by_key(|(c, _)| c.tile_id());
            for (coord, data) in &sorted {
                sink.add(*coord, data).unwrap();
            }
            sink.finish().unwrap();

            let mut got = Vec::new();
            for_each_tile(&path, |format, coord, data| {
                assert_eq!(
                    format,
                    if mlt {
                        TileFormat::Mlt
                    } else {
                        TileFormat::Mvt
                    }
                );
                got.push((coord, data.to_vec()));
                Ok(())
            })
            .unwrap();
            got.sort();
            let mut want = tiles.to_vec();
            want.sort();
            assert_eq!(got, want, "{name}");
        }
    }
}
