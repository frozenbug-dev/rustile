//! Sorting of rendered features into tile order, spilled to disk.
//!
//! Every feature piece gets a `u64` key packing `(tile id, layer, sort key)`. Sorting by it puts
//! tiles in `PMTiles` (Hilbert) order, layers in profile order, and features by the profile's sort
//! key.
//!
//! Features are encoded compactly ([`rustile_core::encode_feature`]) and handed to a
//! [`FeatureStore`], which sorts them on disk and yields them back in output order, grouped by
//! tile and cut into [`Part`]s that threads can read independently. Two backends: [`Backend::Spill`], a plain external merge sort (the default), and
//! [`Backend::Fjall`], a temporary fjall LSM tree.

use std::path::Path;

use rustile_core::{RenderedFeature, encode_feature};

mod fjall_store;
mod spill;

const LAYER_BITS: u32 = 8;
const SORT_BITS: u32 = 24;
/// Bits of a packed key below the tile id.
const TILE_SHIFT: u32 = LAYER_BITS + SORT_BITS;
const SORT_MIN: i32 = -(1 << (SORT_BITS - 1));
const SORT_MAX: i32 = (1 << (SORT_BITS - 1)) - 1;

/// Highest zoom whose tile ids fit the key (ids of z15 are below 2^31).
pub const MAX_ZOOM: u8 = 15;

/// Packs a sort key. `sort_key` is clamped to 24 bits.
#[must_use]
pub fn pack_key(tile_id: u64, layer: u8, sort_key: i32) -> u64 {
    debug_assert!(tile_id < 1 << 32, "tile id {tile_id} does not fit the key");
    let sort = (sort_key.clamp(SORT_MIN, SORT_MAX) - SORT_MIN) as u64;
    (tile_id << TILE_SHIFT) | (u64::from(layer) << SORT_BITS) | sort
}

/// The tile id part of a packed key.
#[must_use]
pub fn key_tile_id(key: u64) -> u64 {
    key >> TILE_SHIFT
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

    /// The features in key order, cut into parts of whole tiles. Call once, after all writers
    /// are dropped, and keep the store until every part is loaded.
    ///
    /// # Errors
    /// When an earlier write failed or the sorted data cannot be opened.
    pub fn parts(&self) -> Result<Parts, Error> {
        Ok(Parts(match &self.0 {
            Inner::Spill(s) => PartsInner::Spill(s.parts(TILE_SHIFT)?),
            Inner::Fjall(s) => PartsInner::Fjall(s.parts()?),
        }))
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
    /// A failed write is recorded and returned by [`FeatureStore::parts`].
    pub fn add(&mut self, key: u64, source: u64, feature: &RenderedFeature) {
        self.buf.clear();
        encode_feature(feature, &mut self.buf);
        match &mut self.inner {
            WriterInner::Spill(w) => w.add(key, source, &self.buf),
            WriterInner::Fjall(w) => w.add(key, source, &self.buf),
        }
    }
}

/// Iterator over the [`Part`]s of a sorted store, in key order.
pub struct Parts(PartsInner);

enum PartsInner {
    Spill(spill::SpillParts),
    Fjall(fjall_store::FjallParts),
}

impl std::fmt::Debug for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts").finish_non_exhaustive()
    }
}

impl Parts {
    /// About how many bytes a part holds once loaded.
    pub fn part_bytes(&self) -> usize {
        match &self.0 {
            PartsInner::Spill(p) => p.part_bytes(),
            PartsInner::Fjall(_) => fjall_store::PART_BYTES,
        }
    }
}

impl Iterator for Parts {
    type Item = Result<Part, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            PartsInner::Spill(p) => p.next().map(|part| Ok(Part(PartInner::Spill(part)))),
            PartsInner::Fjall(p) => p
                .next()
                .map(|batch| batch.map(|b| Part(PartInner::Loaded(b)))),
        }
    }
}

/// A range of whole tiles (or groups of a [`Sorter`]). [`Part::load`] does the reading and
/// merging, so call it on a worker thread.
pub struct Part(PartInner);

enum PartInner {
    Spill(spill::SpillPart),
    /// Fjall reads on the iterating thread.
    Loaded(Batch),
}

impl std::fmt::Debug for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Part").finish_non_exhaustive()
    }
}

impl Part {
    /// Reads the part's records into memory, in order.
    ///
    /// # Errors
    /// When the sorted data cannot be read.
    pub fn load(self) -> Result<Batch, Error> {
        match self.0 {
            PartInner::Spill(part) => part.load(),
            PartInner::Loaded(batch) => Ok(batch),
        }
    }
}

/// The records of a [`Part`], in order.
#[derive(Debug)]
pub struct Batch {
    chunk: spill::Chunk,
    shift: u32,
}

impl Batch {
    /// `chunk` must be sorted; its groups are the records with equal `key >> shift`.
    fn new(chunk: spill::Chunk, shift: u32) -> Self {
        Self { chunk, shift }
    }

    /// The tiles, or groups of a [`Sorter`].
    pub fn tiles(&self) -> impl Iterator<Item = Tile<'_>> {
        let group = |r: &spill::Rec| r.key >> self.shift;
        self.chunk
            .recs
            .chunk_by(move |a, b| group(a) == group(b))
            .map(move |recs| Tile {
                tile_id: group(&recs[0]),
                data: &self.chunk.data,
                recs,
            })
    }
}

/// Encoded features of one tile, in output order.
#[derive(Debug, Clone, Copy)]
pub struct Tile<'a> {
    pub tile_id: u64,
    /// The bytes of the whole batch.
    data: &'a [u8],
    recs: &'a [spill::Rec],
}

impl<'a> Tile<'a> {
    /// Packed key, source and encoded feature of each feature, in output order.
    pub fn entries(&self) -> impl Iterator<Item = (u64, u64, &'a [u8])> + use<'a> {
        let data = self.data;
        self.recs
            .iter()
            .map(move |r| (r.key, r.source, r.bytes(data)))
    }

    /// The encoded features, for [`rustile_core::decode_feature`].
    pub fn features(&self) -> impl ExactSizeIterator<Item = &'a [u8]> + use<'a> {
        let data = self.data;
        self.recs.iter().map(move |r| r.bytes(data))
    }
}

/// An external sort of arbitrary records by `(key, source)`, for data other than features:
/// written from many threads, then read back once in order, grouped by `key >> shift`. Uses the
/// spill backend, so its directory is deleted when the sorter is dropped.
pub struct Sorter {
    store: spill::SpillStore,
    shift: u32,
}

impl std::fmt::Debug for Sorter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sorter")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl Sorter {
    /// An empty sorter in `dir`; `budget` is its in-memory chunk size in bytes.
    ///
    /// # Errors
    /// When the directory cannot be created.
    pub fn create(dir: &Path, budget: usize, shift: u32) -> Result<Self, Error> {
        Ok(Self {
            store: spill::SpillStore::create(dir, budget)?,
            shift,
        })
    }

    /// A buffered writer, one per thread.
    pub fn writer(&self) -> SortWriter<'_> {
        SortWriter(self.store.writer())
    }

    /// Records written so far.
    pub fn len(&self) -> u64 {
        self.store.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes written to disk so far.
    pub fn disk_space(&self) -> u64 {
        self.store.disk_space()
    }

    /// The records in `(key, source)` order, in groups of equal `key >> shift` (the group is
    /// [`Tile::tile_id`]), cut into parts of whole groups. Call once, after all writers are
    /// dropped, and keep the sorter until every part is loaded.
    ///
    /// # Errors
    /// When an earlier write failed.
    pub fn parts(&self) -> Result<Parts, Error> {
        Ok(Parts(PartsInner::Spill(self.store.parts(self.shift)?)))
    }
}

/// Buffers records for a [`Sorter`].
pub struct SortWriter<'a>(spill::SpillWriter<'a>);

impl std::fmt::Debug for SortWriter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SortWriter").finish_non_exhaustive()
    }
}

impl SortWriter<'_> {
    /// Adds a record; equal keys are ordered by `source`. A failed write is returned by
    /// [`Sorter::parts`].
    pub fn add(&mut self, key: u64, source: u64, data: &[u8]) {
        self.0.add(key, source, data);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustile_core::{LayerId, TileCoord, TileGeom, decode_feature};

    use super::*;

    /// Calls `f` on every tile, in order.
    fn for_each_tile(parts: Parts, mut f: impl FnMut(Tile<'_>)) {
        for part in parts {
            part.unwrap().load().unwrap().tiles().for_each(&mut f);
        }
    }

    /// The x of the feature's first point.
    fn first_x(feature: &[u8]) -> i32 {
        match decode_feature(feature).unwrap().geom {
            TileGeom::Points(p) => p[0][0],
            _ => unreachable!(),
        }
    }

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

    #[test]
    fn sorter_groups_records_by_shifted_key() {
        let dir = std::env::temp_dir().join(format!("rustile-sorter-{}", std::process::id()));
        let sorter = Sorter::create(&dir, 1, 4).unwrap();
        {
            let mut w = sorter.writer();
            for (key, source, data) in [(0x21, 2, b"c"), (0x10, 9, b"b"), (0x2f, 1, b"d")] {
                w.add(key, source, data);
            }
            sorter.writer().add(0x10, 3, b"a");
        }
        let mut groups = Vec::new();
        for_each_tile(sorter.parts().unwrap(), |g| {
            let data = g.features().map(|d| d[0]).collect::<Vec<_>>();
            groups.push((g.tile_id, String::from_utf8(data).unwrap()));
        });
        assert_eq!(groups, [(1, "ab".into()), (2, "cd".into())]);
        drop(sorter);
        assert!(!dir.exists());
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

        let mut tiles: Vec<(u64, Vec<i32>)> = Vec::new();
        for_each_tile(store.parts().unwrap(), |t| {
            tiles.push((t.tile_id, t.features().map(first_x).collect()));
        });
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
        for_each_tile(store.parts().unwrap(), |tile| {
            assert!(tile.tile_id >= last);
            last = tile.tile_id;
            count += tile.features().len();
        });
        assert_eq!(count, 100_000);
        drop(store);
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
        let xs = |store: &FeatureStore| {
            let mut xs = Vec::new();
            for_each_tile(store.parts().unwrap(), |t| {
                xs.extend(t.features().map(first_x));
            });
            xs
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
