//! `MBTiles` archives: SQLite, in the deduplicated layout Planetiler writes and Martin reads.
//!
//! - `tiles_shallow` maps each tile (TMS rows, as `MBTiles` requires) to a content id;
//! - `tiles_data` holds each content once;
//! - the `tiles` view joins them for readers that only know the flat layout.
//!
//! Only small tiles (up to [`DEDUP_MAX`] bytes) are deduplicated: identical tiles are the
//! all-ocean, all-land and other fill tiles, which are small, and the hashes of every tile
//! would take gigabytes on the planet.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use flate2::Compression;
use flate2::write::GzEncoder;
use rusqlite::{Connection, params};
use rustile_core::TileCoord;
use twox_hash::XxHash3_128;

use crate::{ArchiveInfo, generator, part_path, vector_layers};

/// Tiles up to this many bytes (as stored) are deduplicated.
const DEDUP_MAX: usize = 1024;

const SCHEMA: &str = "
CREATE TABLE metadata (name TEXT NOT NULL PRIMARY KEY, value TEXT);
CREATE TABLE tiles_data (tile_data_id INTEGER PRIMARY KEY, tile_data BLOB);
CREATE TABLE tiles_shallow (
    zoom_level INTEGER,
    tile_column INTEGER,
    tile_row INTEGER,
    tile_data_id INTEGER,
    PRIMARY KEY (zoom_level, tile_column, tile_row)
) WITHOUT ROWID;
CREATE VIEW tiles AS
SELECT tiles_shallow.zoom_level, tiles_shallow.tile_column, tiles_shallow.tile_row,
       tiles_data.tile_data
FROM tiles_shallow
JOIN tiles_data ON tiles_shallow.tile_data_id = tiles_data.tile_data_id;
";

/// Writes a new `MBTiles` archive. Tiles may come in any order; each tile once.
pub struct MbTilesSink {
    conn: Connection,
    path: PathBuf,
    part: PathBuf,
    gzip: bool,
    /// Content hash → id of the small tiles written so far.
    seen: HashMap<u128, i64>,
    next_id: i64,
    buf: Vec<u8>,
}

impl std::fmt::Debug for MbTilesSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MbTilesSink")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl MbTilesSink {
    pub fn create(path: &Path, info: &ArchiveInfo<'_>) -> Result<Self> {
        let part = part_path(path);
        if part.exists() {
            std::fs::remove_file(&part).with_context(|| format!("removing {}", part.display()))?;
        }
        let conn =
            Connection::open(&part).with_context(|| format!("creating {}", part.display()))?;
        // A new file nobody reads yet: no journal, no syncs until the end.
        conn.execute_batch(
            "PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA cache_size = -262144;
             PRAGMA temp_store = MEMORY;",
        )?;
        conn.execute_batch(SCHEMA)?;
        write_metadata(&conn, info)?;
        conn.execute_batch("BEGIN")?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
            part,
            gzip: !info.mlt,
            seen: HashMap::new(),
            next_id: 1,
            buf: Vec::new(),
        })
    }

    /// Adds an uncompressed tile (MVT is gzipped, as `MBTiles` requires; MLT is stored as is).
    pub fn add(&mut self, tile: TileCoord, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut buf = std::mem::take(&mut self.buf);
        let stored = stored_bytes(self.gzip, data, &mut buf)?;
        let key = (stored.len() <= DEDUP_MAX).then(|| XxHash3_128::oneshot(stored));
        let id = if let Some(&id) = key.and_then(|k| self.seen.get(&k)) {
            id
        } else {
            let id = self.next_id;
            self.next_id += 1;
            self.conn
                .prepare_cached("INSERT INTO tiles_data (tile_data_id, tile_data) VALUES (?1, ?2)")?
                .execute(params![id, stored])?;
            if let Some(k) = key {
                self.seen.insert(k, id);
            }
            id
        };
        self.conn
            .prepare_cached(
                "INSERT INTO tiles_shallow (zoom_level, tile_column, tile_row, tile_data_id)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![tile.z, tile.x, tms_row(tile), id])?;
        self.buf = buf;
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        self.conn
            .close()
            .map_err(|(_, e)| e)
            .with_context(|| format!("closing {}", self.part.display()))?;
        std::fs::rename(&self.part, &self.path)
            .with_context(|| format!("renaming {}", self.part.display()))
    }
}

/// `MBTiles` numbers rows from the south (TMS).
fn tms_row(tile: TileCoord) -> u32 {
    (1u32 << tile.z) - 1 - tile.y
}

/// The bytes to store for a tile: gzipped into `buf`, or `data` itself.
fn stored_bytes<'a>(gzip: bool, data: &'a [u8], buf: &'a mut Vec<u8>) -> Result<&'a [u8]> {
    if !gzip {
        return Ok(data);
    }
    buf.clear();
    let mut encoder = GzEncoder::new(std::mem::take(buf), Compression::default());
    encoder.write_all(data)?;
    *buf = encoder.finish()?;
    Ok(buf)
}

fn write_metadata(conn: &Connection, info: &ArchiveInfo<'_>) -> Result<()> {
    let [min_lon, min_lat, max_lon, max_lat] = info.bounds;
    let json = serde_json::json!({ "vector_layers": vector_layers(info) }).to_string();
    let rows = [
        ("name", info.name.to_owned()),
        ("format", info.format().to_owned()),
        ("type", "baselayer".to_owned()),
        ("generator", generator().to_owned()),
        ("minzoom", info.min_zoom.to_string()),
        ("maxzoom", info.max_zoom.to_string()),
        ("bounds", format!("{min_lon},{min_lat},{max_lon},{max_lat}")),
        (
            "center",
            format!(
                "{},{},{}",
                info.center[0],
                info.center[1],
                info.center_zoom()
            ),
        ),
        ("json", json),
    ];
    let mut insert = conn.prepare("INSERT INTO metadata (name, value) VALUES (?1, ?2)")?;
    for (name, value) in rows {
        insert.execute([name, &value])?;
    }
    if let Some(attribution) = info.attribution {
        insert.execute(["attribution", attribution])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(mlt: bool) -> ArchiveInfo<'static> {
        ArchiveInfo {
            name: "test",
            mlt,
            min_zoom: 0,
            max_zoom: 14,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: [0.0, 0.0],
            layers: &[],
            attribution: None,
        }
    }

    fn dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustile-mbtiles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Tile (z, x, XYZ y) → stored bytes, through the `tiles` view.
    fn tiles(path: &Path) -> Vec<(u8, u32, u32, Vec<u8>)> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles")
            .unwrap();
        let mut tiles: Vec<_> = stmt
            .query_map([], |row| {
                let z: u8 = row.get(0)?;
                let row_tms: u32 = row.get(2)?;
                Ok((z, row.get(1)?, (1u32 << z) - 1 - row_tms, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        tiles.sort();
        tiles
    }

    fn count(path: &Path, table: &str) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn standalone_archives_open_at_their_only_zoom() {
        let mut archive = info(true);
        assert_eq!(archive.center_zoom(), 12);
        archive.min_zoom = 15;
        archive.max_zoom = 15;
        assert_eq!(archive.center_zoom(), 15);
    }

    #[test]
    fn writes_and_deduplicates() {
        let path = dir("dedup").join("t.mbtiles");
        let mut sink = MbTilesSink::create(&path, &info(true)).unwrap();
        let ocean = [1u8, 2, 3];
        let big = vec![7u8; DEDUP_MAX + 1];
        sink.add(TileCoord::new(1, 0, 0), &ocean).unwrap();
        sink.add(TileCoord::new(1, 1, 0), &ocean).unwrap();
        sink.add(TileCoord::new(1, 0, 1), &big).unwrap();
        sink.add(TileCoord::new(1, 1, 1), &big).unwrap();
        sink.finish().unwrap();
        assert!(!part_path(&path).exists());

        // Small identical tiles share one content; big ones do not.
        assert_eq!(count(&path, "tiles_data"), 3);
        let got = tiles(&path);
        assert_eq!(got.len(), 4);
        assert_eq!(got[0], (1, 0, 0, ocean.to_vec()));
        assert_eq!(got[1], (1, 0, 1, big));
    }

    #[test]
    fn gzips_mvt() {
        let path = dir("gzip").join("t.mbtiles");
        let mut sink = MbTilesSink::create(&path, &info(false)).unwrap();
        sink.add(TileCoord::new(0, 0, 0), b"tile").unwrap();
        sink.finish().unwrap();
        let (_, _, _, data) = tiles(&path).remove(0);
        let mut out = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&data[..]), &mut out)
            .unwrap();
        assert_eq!(out, "tile");
    }
}
