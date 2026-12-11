//! Sorting of rendered features into tile order, spilled to disk.
//!
//! Every feature piece gets a `u64` key packing `(tile id, layer, sort key)`. Sorting by it puts
//! tiles in `PMTiles` (Hilbert) order, layers in profile order, and features by the profile's sort
//! key.
//!
//! Features are encoded compactly ([`rustile_core::encode_feature`]) and handed to a
//! [`FeatureStore`], which sorts them on disk and yields them back in output order, grouped by
//! tile. Two backends: [`Backend::Spill`], a plain external merge sort (the default), and
//! [`Backend::Fjall`], a temporary fjall LSM tree.

use std::path::Path;

use rustile_core::{RenderedFeature, encode_feature};

mod fjall_store;
mod spill;

const LAYER_BITS: u32 = 8;
const SORT_BITS: u32 = 24;
const SORT_MIN: i32 = -(1 << (SORT_BITS - 1));
const SORT_MAX: i32 = (1 << (SORT_BITS - 1)) - 1;

/// Highest zoom whose tile ids fit the key (ids of z15 are below 2^31).
pub const MAX_ZOOM: u8 = 15;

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

/// Failure of the feature store.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Fjall(fjall::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "feature store i/o: {e}"),
            Self::Fjall(e) => write!(f, "feature store (fjall): {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Fjall(e) => Some(e),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<fjall::Error> for Error {
    fn from(e: fjall::Error) -> Self {
        Self::Fjall(e)
    }
}

/// How a [`FeatureStore`] sorts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// External merge sort; `budget` is the in-memory chunk size in bytes.
    Spill { budget: usize },
    /// A temporary fjall keyspace.
    Fjall,
}

/// Rendered features, sorted on disk by `(key, source)`.
pub struct FeatureStore(Inner);

enum Inner {
    Spill(spill::SpillStore),
    Fjall(fjall_store::FjallStore),
}

impl std::fmt::Debug for FeatureStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeatureStore")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl FeatureStore {
    /// Creates an empty store in `dir`, which is deleted when the store is dropped.
    ///
    /// # Errors
    /// When the directory or database cannot be created.
    pub fn create(dir: &Path, backend: Backend) -> Result<Self, Error> {
        Ok(Self(match backend {
            Backend::Spill { budget } => Inner::Spill(spill::SpillStore::create(dir, budget)?),
            Backend::Fjall => Inner::Fjall(fjall_store::FjallStore::create(dir)?),
        }))
    }

    /// Reopens a store that [`FeatureStore::checkpoint`] left in `dir`, with the `meta` given
    /// then. `None` when `dir` holds no complete checkpoint, or for the fjall backend.
    ///
    /// # Errors
    /// When the checkpoint cannot be read.
    pub fn open(dir: &Path, backend: Backend) -> Result<Option<(Self, String)>, Error> {
        Ok(match backend {
            Backend::Spill { budget } => spill::SpillStore::open(dir, budget)?
                .map(|(store, meta)| (Self(Inner::Spill(store)), meta)),
            Backend::Fjall => None,
        })
    }

    /// Makes the features durable so that a later build can [`FeatureStore::open`] them instead
    /// of rendering again; the directory then outlives the store until
    /// [`FeatureStore::remove`]. Returns `false` when the backend cannot (fjall). Call after all
    /// writers are dropped.
    ///
    /// # Errors
    /// When writing or syncing fails.
    pub fn checkpoint(&self, meta: &str) -> Result<bool, Error> {
        match &self.0 {
            Inner::Spill(s) => s.checkpoint(meta).map(|()| true),
            Inner::Fjall(_) => Ok(false),
        }
    }

    /// Drops the store and deletes its directory, also after a checkpoint.
    pub fn remove(self) {
        match self.0 {
            Inner::Spill(s) => s.remove(),
            Inner::Fjall(s) => drop(s),
        }
    }

    /// A buffered writer. Use one per thread or per unit of work; it hands its features to the
    /// store when its buffer fills and on drop.
    pub fn writer(&self) -> Writer<'_> {
        Writer {
            inner: match &self.0 {
                Inner::Spill(s) => WriterInner::Spill(s.writer()),
                Inner::Fjall(s) => WriterInner::Fjall(s.writer()),
            },
            buf: Vec::new(),
        }
    }

    /// Number of features written so far.
    pub fn len(&self) -> u64 {
        match &self.0 {
            Inner::Spill(s) => s.len(),
            Inner::Fjall(s) => s.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes written to disk so far.
    pub fn disk_space(&self) -> u64 {
        match &self.0 {
            Inner::Spill(s) => s.disk_space(),
            Inner::Fjall(s) => s.disk_space(),
        }
    }

    /// Iterates the features in key order, grouped by tile. Call once, after all writers are
    /// dropped.
    ///
    /// # Errors
    /// When an earlier write failed or the sorted data cannot be opened.
    pub fn tiles(&self) -> Result<Tiles, Error> {
        Ok(Tiles(match &self.0 {
            Inner::Spill(s) => TilesInner::Spill(s.tiles()?),
            Inner::Fjall(s) => TilesInner::Fjall(s.tiles()?),
        }))
    }
}

/// An external merge sort of raw records: a `u64` key, a `u64` second key and bytes, sorted by
/// both keys. For bulk loading data that arrives out of order (the update state's indexes) into
/// stores that take it fastest in order. Same machinery and memory bound as the spill backend:
/// about twice `budget`.
pub struct Sorter(spill::SpillStore);

impl std::fmt::Debug for Sorter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sorter")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl Sorter {
    /// Creates an empty sorter in `dir`, which is deleted when the sorter is dropped.
    ///
    /// # Errors
    /// When the directory cannot be created.
    pub fn create(dir: &Path, budget: usize) -> Result<Self, Error> {
        Ok(Self(spill::SpillStore::create(dir, budget)?))
    }

    /// Like [`Sorter::create`], sorting each full chunk on `threads` threads rather than one per
    /// CPU: for many sorters filled at once, whose sorts then run side by side.
    pub fn with_threads(dir: &Path, budget: usize, threads: usize) -> Result<Self, Error> {
        Ok(Self(spill::SpillStore::with_threads(
            dir,
            budget,
            threads.max(1),
        )?))
    }

    /// A buffered writer; use one per thread or unit of work.
    pub fn writer(&self) -> SorterWriter<'_> {
        SorterWriter(self.0.writer())
    }

    /// Records written so far.
    pub fn len(&self) -> u64 {
        self.0.len()
    }

    /// Bytes spilled to disk so far.
    pub fn disk_space(&self) -> u64 {
        self.0.disk_space()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Calls `f` with every record in key order. Call once, after all writers are dropped.
    ///
    /// # Errors
    /// When an earlier write failed, reading the sorted runs fails, or `f` fails.
    pub fn for_each<E: From<Error>>(
        &self,
        f: impl FnMut(u64, u64, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.0.tiles().map_err(E::from)?.for_each_record(f)
    }
}

/// Buffers records for a [`Sorter`]; hands them over when its buffer fills and on drop.
pub struct SorterWriter<'a>(spill::SpillWriter<'a>);

impl std::fmt::Debug for SorterWriter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SorterWriter").finish_non_exhaustive()
    }
}

impl SorterWriter<'_> {
    /// Adds a record. A failed write is recorded and returned by [`Sorter::for_each`].
    pub fn add(&mut self, key: u64, second: u64, data: &[u8]) {
        self.0.add(key, second, data);
    }
}

/// Encodes features and buffers them for a [`FeatureStore`].
pub struct Writer<'a> {
    inner: WriterInner<'a>,
    buf: Vec<u8>,
}

enum WriterInner<'a> {
    Spill(spill::SpillWriter<'a>),
    Fjall(fjall_store::FjallWriter<'a>),
}

impl std::fmt::Debug for Writer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer<'_> {
    /// Adds a feature under the packed `key`; `source` breaks ties between equal keys.
    ///
    /// A failed write is recorded and returned by [`FeatureStore::tiles`].
    pub fn add(&mut self, key: u64, source: u64, feature: &RenderedFeature) {
        self.buf.clear();
        encode_feature(feature, &mut self.buf);
        match &mut self.inner {
            WriterInner::Spill(w) => w.add(key, source, &self.buf),
            WriterInner::Fjall(w) => w.add(key, source, &self.buf),
        }
    }
}

/// Encoded features of one tile, in output order, stored back to back.
#[derive(Debug, Default)]
pub struct Tile {
    pub tile_id: u64,
    data: Vec<u8>,
    ends: Vec<usize>,
    /// Packed key and source of each feature.
    ids: Vec<(u64, u64)>,
}

impl Tile {
    fn new(tile_id: u64) -> Self {
        Self {
            tile_id,
            ..Self::default()
        }
    }

    /// A tile of `features` (packed key, source, encoded feature), which must be in key order.
    #[must_use]
    pub fn from_entries<'a>(
        tile_id: u64,
        features: impl IntoIterator<Item = (u64, u64, &'a [u8])>,
    ) -> Self {
        let mut tile = Self::new(tile_id);
        for (key, source, data) in features {
            tile.push(key, source, data);
        }
        tile
    }

    fn push(&mut self, key: u64, source: u64, feature: &[u8]) {
        self.data.extend_from_slice(feature);
        self.ends.push(self.data.len());
        self.ids.push((key, source));
    }

    /// Packed key, source and encoded feature of each feature, in output order.
    pub fn entries(&self) -> impl Iterator<Item = (u64, u64, &[u8])> {
        self.ids
            .iter()
            .zip(self.features())
            .map(|(&(key, source), data)| (key, source, data))
    }

    /// The encoded features, for [`rustile_core::decode_feature`].
    pub fn features(&self) -> impl Iterator<Item = &[u8]> {
        let starts = std::iter::once(0).chain(self.ends.iter().copied());
        starts.zip(&self.ends).map(|(a, &b)| &self.data[a..b])
    }

    /// Total encoded bytes.
    pub fn bytes(&self) -> usize {
        self.data.len()
    }
}

/// Iterator over the tiles of a [`FeatureStore`].
pub struct Tiles(TilesInner);

enum TilesInner {
    Spill(spill::SpillTiles),
    Fjall(fjall_store::FjallTiles),
}

impl std::fmt::Debug for Tiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tiles").finish_non_exhaustive()
    }
}

impl Iterator for Tiles {
    type Item = Result<Tile, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            TilesInner::Spill(t) => t.next(),
            TilesInner::Fjall(t) => t.next(),
        }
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
    fn stores_group_tiles_in_key_order() {
        // A tiny spill budget forces several runs on disk plus the last chunk in memory.
        for (name, backend) in [
            ("spill", Backend::Spill { budget: 1 }),
            ("spill-mem", Backend::Spill { budget: 1 << 30 }),
            ("fjall", Backend::Fjall),
        ] {
            store_groups_tiles(name, backend);
        }
    }

    fn store_groups_tiles(name: &str, backend: Backend) {
        let dir = std::env::temp_dir().join(format!("rustile-sort-{name}-{}", std::process::id()));
        let store = FeatureStore::create(&dir, backend).unwrap();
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
            // Same key from another writer: ordered by source.
            w2.add(pack_key(b.tile_id(), 0, 0), 1, &feature(b, 4));
        }
        assert_eq!(store.len(), 4);

        let tiles: Vec<(u64, Vec<i32>)> = store
            .tiles()
            .unwrap()
            .map(|t| {
                let t = t.unwrap();
                let xs = t
                    .features()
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

    /// Many writers on the rayon pool against a budget of a few writer flushes: writers wait
    /// for spills, spills sort on their own pool, and every feature comes back once, in order.
    #[test]
    fn spill_store_under_contention() {
        use rayon::prelude::*;
        let dir = std::env::temp_dir().join(format!("rustile-sort-busy-{}", std::process::id()));
        let store = FeatureStore::create(&dir, Backend::Spill { budget: 16 << 10 }).unwrap();
        (0..2_000u64).into_par_iter().for_each(|i| {
            let mut w = store.writer();
            for j in 0..50u64 {
                let tile = TileCoord::new(14, (i * 7 + j) as u32 % 4096, (i * 13) as u32 % 4096);
                let feature = RenderedFeature {
                    tile,
                    layer: LayerId(0),
                    geom: TileGeom::Points(vec![[j as i32, 0]]),
                    attrs: Arc::from(vec![]),
                };
                w.add(pack_key(tile.tile_id(), 0, 0), i << 8 | j, &feature);
            }
        });
        assert_eq!(store.len(), 100_000);
        let mut last = 0;
        let mut count = 0;
        for tile in store.tiles().unwrap() {
            let tile = tile.unwrap();
            assert!(tile.tile_id >= last);
            last = tile.tile_id;
            count += tile.features().count();
        }
        assert_eq!(count, 100_000);
        drop(store);
        assert!(!dir.exists());
    }

    #[test]
    fn sorter_yields_records_in_key_order() {
        let dir = std::env::temp_dir().join(format!("rustile-sorter-{}", std::process::id()));
        // A tiny budget: one run per writer flush, plus records still in memory.
        let sorter = Sorter::create(&dir, 1).unwrap();
        {
            let mut a = sorter.writer();
            let mut b = sorter.writer();
            a.add(5, 1, b"e");
            b.add(u64::MAX, 0, b"");
            a.add(1, 9, b"b");
            drop(a);
            b.add(1, 2, b"a");
            b.add(3, 0, b"c");
        }
        let mut c = sorter.writer();
        c.add(3, 0, b"d");
        drop(c);
        assert_eq!(sorter.len(), 6);
        let mut out = Vec::new();
        sorter
            .for_each(|k, s, d| {
                out.push((k, s, d.to_vec()));
                Ok::<(), Error>(())
            })
            .unwrap();
        let keys: Vec<(u64, u64)> = out.iter().map(|r| (r.0, r.1)).collect();
        assert_eq!(
            keys,
            [(1, 2), (1, 9), (3, 0), (3, 0), (5, 1), (u64::MAX, 0)]
        );
        assert_eq!(out[0].2, b"a");
        drop(sorter);
        assert!(!dir.exists());
    }

    /// A long-lived writer of records without bytes still hands them over as its buffer fills,
    /// instead of keeping them all until it is dropped.
    #[test]
    fn sorter_writer_flushes_records_without_bytes() {
        let dir = std::env::temp_dir().join(format!("rustile-sorter-idx-{}", std::process::id()));
        let sorter = Sorter::create(&dir, 1 << 20).unwrap();
        let mut w = sorter.writer();
        for i in 0..1_000_000u64 {
            w.add(i.wrapping_mul(0x9e37_79b9_7f4a_7c15), i, &[]);
        }
        assert!(
            sorter.disk_space() > 0,
            "nothing spilled while the writer was alive"
        );
        drop(w);
        let mut n = 0;
        let mut last = 0;
        sorter
            .for_each(|k, _, _| {
                assert!(k >= last);
                last = k;
                n += 1;
                Ok::<(), Error>(())
            })
            .unwrap();
        assert_eq!(n, 1_000_000);
        drop(sorter);
        assert!(!dir.exists());
    }

    #[test]
    fn checkpointed_store_reopens() {
        let dir = std::env::temp_dir().join(format!("rustile-sort-ckpt-{}", std::process::id()));
        let feature = |x: i32| RenderedFeature {
            tile: TileCoord::new(0, 0, 0),
            layer: LayerId(0),
            geom: TileGeom::Points(vec![[x, 0]]),
            attrs: Arc::from(vec![]),
        };
        let xs = |store: &FeatureStore| -> Vec<i32> {
            store
                .tiles()
                .unwrap()
                .flat_map(|t| {
                    t.unwrap()
                        .features()
                        .map(|v| match decode_feature(v).unwrap().geom {
                            TileGeom::Points(p) => p[0][0],
                            _ => unreachable!(),
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        // A budget of one spills every writer flush: one run per writer, and the rest in memory
        // until the checkpoint.
        let backend = Backend::Spill { budget: 1 };
        let store = FeatureStore::create(&dir, backend).unwrap();
        for x in [3, 1, 2] {
            store.writer().add(pack_key(0, 0, x), 0, &feature(x));
        }
        assert!(store.checkpoint("bounds 1 2 3 4").unwrap());
        drop(store);
        assert!(dir.join("manifest").exists(), "kept after a checkpoint");

        let (store, meta) = FeatureStore::open(&dir, backend).unwrap().unwrap();
        assert_eq!(meta, "bounds 1 2 3 4");
        assert_eq!(store.len(), 3);
        assert_eq!(xs(&store), [1, 2, 3]);
        drop(store);

        // A truncated run is not a checkpoint.
        let run = dir.join("run-00000.bin");
        let len = std::fs::metadata(&run).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&run)
            .unwrap()
            .set_len(len - 1)
            .unwrap();
        assert!(FeatureStore::open(&dir, backend).unwrap().is_none());

        let store = FeatureStore::create(&dir, backend).unwrap();
        store.remove();
        assert!(!dir.exists());
        assert!(FeatureStore::open(&dir, backend).unwrap().is_none());
    }
}
