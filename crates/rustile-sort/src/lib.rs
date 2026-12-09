//! Sorting of rendered features into tile order, spilled to disk.
//!
//! Every feature piece gets a `u64` key packing `(tile id, layer, sort key)`. Sorting by it puts
//! tiles in `PMTiles` (Hilbert) order, layers in profile order, and features by the profile's sort
//! key.
//!
//! Features are encoded compactly ([`rustile_core::encode_feature`]) and written to a temporary
//! [fjall](https://docs.rs/fjall) keyspace, an LSM tree, so its memtable flushes and compaction do
//! the external sort. Iterating the keyspace yields the features in output order, grouped by tile.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use fjall::{Database, Keyspace, KeyspaceCreateOptions, Slice};
use rustile_core::{RenderedFeature, encode_feature};

const LAYER_BITS: u32 = 8;
const SORT_BITS: u32 = 24;
const SORT_MIN: i32 = -(1 << (SORT_BITS - 1));
const SORT_MAX: i32 = (1 << (SORT_BITS - 1)) - 1;

/// Highest zoom whose tile ids fit the key (ids of z15 are below 2^31).
pub const MAX_ZOOM: u8 = 15;

/// Buffered bytes after which a [`Writer`] commits a batch.
const BATCH_BYTES: usize = 4 << 20;

/// Packs a sort key. `sort_key` is clamped to 24 bits.
#[must_use]
pub fn pack_key(tile_id: u64, layer: u8, sort_key: i32) -> u64 {
    debug_assert!(tile_id < 1 << 32, "tile id {tile_id} does not fit the key");
    let sort = (sort_key.clamp(SORT_MIN, SORT_MAX) - SORT_MIN) as u64;
    (tile_id << (LAYER_BITS + SORT_BITS)) | (u64::from(layer) << SORT_BITS) | sort
}

/// The tile id part of a packed key.
#[must_use]
pub fn key_tile_id(key: u64) -> u64 {
    key >> (LAYER_BITS + SORT_BITS)
}

pub type Error = fjall::Error;

/// Rendered features on disk, sorted by key.
///
/// Stored keys are 24 bytes, big-endian so byte order is numeric order: the packed key, the
/// source key (a deterministic tie-breaker), and a writer id and sequence that keep keys unique.
pub struct FeatureStore {
    db: Database,
    features: Keyspace,
    next_writer: AtomicU32,
    count: AtomicU64,
    /// First failed commit of a [`Writer`].
    error: Mutex<Option<Error>>,
}

impl std::fmt::Debug for FeatureStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeatureStore")
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

impl FeatureStore {
    /// Creates an empty store in `dir`, which is deleted when the store is dropped.
    ///
    /// # Errors
    /// When the database cannot be created.
    pub fn create(dir: &Path) -> Result<Self, Error> {
        let db = Database::builder(dir)
            .temporary(true)
            .manual_journal_persist(true)
            .cache_size(64 << 20)
            .open()?;
        let features = db.keyspace("features", || {
            KeyspaceCreateOptions::default()
                .manual_journal_persist(true)
                .max_memtable_size(64 << 20)
        })?;
        Ok(Self {
            db,
            features,
            next_writer: AtomicU32::new(0),
            count: AtomicU64::new(0),
            error: Mutex::new(None),
        })
    }

    /// A buffered writer. Use one per thread or per unit of work; it commits on drop.
    pub fn writer(&self) -> Writer<'_> {
        Writer {
            store: self,
            id: self.next_writer.fetch_add(1, Ordering::Relaxed),
            seq: 0,
            items: Vec::new(),
            bytes: 0,
            buf: Vec::new(),
        }
    }

    /// Number of features written so far.
    pub fn len(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes on disk (compressed).
    pub fn disk_space(&self) -> u64 {
        self.features.disk_space()
    }

    /// Iterates the features in key order, grouped by tile.
    ///
    /// # Errors
    /// When an earlier write failed.
    pub fn tiles(&self) -> Result<Tiles, Error> {
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e);
        }
        Ok(Tiles {
            iter: self.features.iter(),
            next: None,
        })
    }
}

/// Buffers encoded features and commits them to the store in batches.
pub struct Writer<'a> {
    store: &'a FeatureStore,
    id: u32,
    seq: u32,
    items: Vec<([u8; 24], Vec<u8>)>,
    bytes: usize,
    buf: Vec<u8>,
}

impl std::fmt::Debug for Writer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer")
            .field("id", &self.id)
            .field("buffered", &self.items.len())
            .finish_non_exhaustive()
    }
}

impl Writer<'_> {
    /// Adds a feature under the packed `key`; `source` breaks ties between equal keys.
    ///
    /// A failed commit is recorded and returned by [`FeatureStore::tiles`].
    pub fn add(&mut self, key: u64, source: u64, feature: &RenderedFeature) {
        let mut k = [0u8; 24];
        k[..8].copy_from_slice(&key.to_be_bytes());
        k[8..16].copy_from_slice(&source.to_be_bytes());
        k[16..20].copy_from_slice(&self.id.to_be_bytes());
        k[20..].copy_from_slice(&self.seq.to_be_bytes());
        self.seq += 1;

        self.buf.clear();
        encode_feature(feature, &mut self.buf);
        self.bytes += k.len() + self.buf.len();
        self.items.push((k, self.buf.clone()));
        if self.bytes >= BATCH_BYTES {
            self.flush_or_record();
        }
    }

    fn flush_or_record(&mut self) {
        if let Err(e) = self.flush() {
            self.store
                .error
                .lock()
                .expect("lock poisoned")
                .get_or_insert(e);
        }
    }

    /// Commits the buffered features.
    ///
    /// # Errors
    /// When the write to the store fails.
    pub fn flush(&mut self) -> Result<(), Error> {
        if self.items.is_empty() {
            return Ok(());
        }
        let mut batch = self.store.db.batch();
        let n = self.items.len() as u64;
        for (k, v) in self.items.drain(..) {
            batch.insert(&self.store.features, k, v);
        }
        self.bytes = 0;
        batch.commit()?;
        self.store.count.fetch_add(n, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        self.flush_or_record();
    }
}

/// Encoded features of one tile, in output order.
#[derive(Debug)]
pub struct Tile {
    pub tile_id: u64,
    pub features: Vec<Slice>,
}

/// Iterator over the tiles of a [`FeatureStore`].
pub struct Tiles {
    iter: fjall::Iter,
    next: Option<(u64, Slice)>,
}

impl std::fmt::Debug for Tiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tiles").finish_non_exhaustive()
    }
}

impl Tiles {
    fn pull(&mut self) -> Option<Result<(u64, Slice), Error>> {
        let (k, v) = match self.iter.next()?.into_inner() {
            Ok(kv) => kv,
            Err(e) => return Some(Err(e)),
        };
        let key = u64::from_be_bytes(k[..8].try_into().expect("24-byte key"));
        Some(Ok((key_tile_id(key), v)))
    }
}

impl Iterator for Tiles {
    type Item = Result<Tile, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let (tile_id, first) = match self.next.take() {
            Some(item) => item,
            None => match self.pull()? {
                Ok(item) => item,
                Err(e) => return Some(Err(e)),
            },
        };
        let mut features = vec![first];
        loop {
            match self.pull() {
                None => break,
                Some(Err(e)) => return Some(Err(e)),
                Some(Ok((id, v))) if id == tile_id => features.push(v),
                Some(Ok(item)) => {
                    self.next = Some(item);
                    break;
                }
            }
        }
        Some(Ok(Tile { tile_id, features }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustile_core::{LayerId, TileCoord, TileGeom, decode_feature};

    use super::*;

    #[test]
    fn key_orders_by_tile_then_layer_then_sort_key() {
        let mut keys = [
            pack_key(2, 0, -5),
            pack_key(1, 1, i32::MIN),
            pack_key(1, 0, 100),
            pack_key(1, 0, -100),
        ];
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                pack_key(1, 0, -100),
                pack_key(1, 0, 100),
                pack_key(1, 1, i32::MIN),
                pack_key(2, 0, -5)
            ]
        );
        assert_eq!(key_tile_id(pack_key(123_456, 7, 9)), 123_456);
    }

    #[test]
    fn store_groups_tiles_in_key_order() {
        let dir = std::env::temp_dir().join(format!("rustile-sort-test-{}", std::process::id()));
        let store = FeatureStore::create(&dir).unwrap();
        let feature = |tile: TileCoord, x: i32| RenderedFeature {
            tile,
            layer: LayerId(0),
            geom: TileGeom::Points(vec![[x, 0]]),
            attrs: Arc::from(vec![]),
        };
        let a = TileCoord::new(1, 0, 0);
        let b = TileCoord::new(1, 1, 1);
        {
            let mut w1 = store.writer();
            let mut w2 = store.writer();
            w1.add(pack_key(b.tile_id(), 0, 0), 0, &feature(b, 3));
            w2.add(pack_key(a.tile_id(), 1, 0), 0, &feature(a, 2));
            w1.add(pack_key(a.tile_id(), 0, 5), 0, &feature(a, 1));
            // Same key and source from another writer: kept, not overwritten.
            w2.add(pack_key(b.tile_id(), 0, 0), 0, &feature(b, 4));
        }
        assert_eq!(store.len(), 4);

        let tiles: Vec<(u64, Vec<i32>)> = store
            .tiles()
            .unwrap()
            .map(|t| {
                let t = t.unwrap();
                let xs = t
                    .features
                    .iter()
                    .map(|v| match decode_feature(v).unwrap().geom {
                        TileGeom::Points(p) => p[0][0],
                        _ => unreachable!(),
                    })
                    .collect();
                (t.tile_id, xs)
            })
            .collect();
        assert_eq!(
            tiles,
            [(a.tile_id(), vec![1, 2]), (b.tile_id(), vec![3, 4])]
        );
        drop(store);
        assert!(!dir.exists());
    }
}
