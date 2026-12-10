//! Backend on a temporary fjall keyspace: the LSM tree does the external sort.
//!
//! Stored keys are 24 bytes, big-endian so byte order is numeric order: the packed key, the
//! source key, and a writer id and sequence that keep keys unique.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use fjall::{Database, Keyspace, KeyspaceCreateOptions};

use crate::{Error, Tile, key_tile_id};

/// Buffered bytes after which a writer commits a batch.
const BATCH_BYTES: usize = 4 << 20;

pub(crate) struct FjallStore {
    db: Database,
    features: Keyspace,
    next_writer: AtomicU32,
    count: AtomicU64,
    /// First failed commit of a writer.
    error: Mutex<Option<Error>>,
}

impl FjallStore {
    pub(crate) fn create(dir: &Path) -> Result<Self, Error> {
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

    pub(crate) fn writer(&self) -> FjallWriter<'_> {
        FjallWriter {
            store: self,
            id: self.next_writer.fetch_add(1, Ordering::Relaxed),
            seq: 0,
            items: Vec::new(),
            bytes: 0,
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub(crate) fn disk_space(&self) -> u64 {
        self.features.disk_space()
    }

    pub(crate) fn tiles(&self) -> Result<FjallTiles, Error> {
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e);
        }
        Ok(FjallTiles {
            iter: self.features.iter(),
            next: None,
        })
    }
}

pub(crate) struct FjallWriter<'a> {
    store: &'a FjallStore,
    id: u32,
    seq: u32,
    items: Vec<([u8; 24], Vec<u8>)>,
    bytes: usize,
}

impl FjallWriter<'_> {
    pub(crate) fn add(&mut self, key: u64, source: u64, data: &[u8]) {
        let mut k = [0u8; 24];
        k[..8].copy_from_slice(&key.to_be_bytes());
        k[8..16].copy_from_slice(&source.to_be_bytes());
        k[16..20].copy_from_slice(&self.id.to_be_bytes());
        k[20..].copy_from_slice(&self.seq.to_be_bytes());
        self.seq += 1;
        self.bytes += k.len() + data.len();
        self.items.push((k, data.to_vec()));
        if self.bytes >= BATCH_BYTES {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let mut batch = self.store.db.batch();
        let n = self.items.len() as u64;
        for (k, v) in self.items.drain(..) {
            batch.insert(&self.store.features, k, v);
        }
        self.bytes = 0;
        match batch.commit() {
            Ok(()) => {
                self.store.count.fetch_add(n, Ordering::Relaxed);
            }
            Err(e) => {
                self.store
                    .error
                    .lock()
                    .expect("lock poisoned")
                    .get_or_insert(e.into());
            }
        }
    }
}

impl Drop for FjallWriter<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

pub(crate) struct FjallTiles {
    iter: fjall::Iter,
    next: Option<Entry>,
}

/// Tile id, packed key, source and encoded feature.
type Entry = (u64, u64, u64, fjall::Slice);

impl FjallTiles {
    fn pull(&mut self) -> Option<Result<Entry, Error>> {
        let (k, v) = match self.iter.next()?.into_inner() {
            Ok(kv) => kv,
            Err(e) => return Some(Err(e.into())),
        };
        let key = u64::from_be_bytes(k[..8].try_into().expect("24-byte key"));
        let source = u64::from_be_bytes(k[8..16].try_into().expect("24-byte key"));
        Some(Ok((key_tile_id(key), key, source, v)))
    }
}

impl Iterator for FjallTiles {
    type Item = Result<Tile, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let (tile_id, key, source, first) = match self.next.take() {
            Some(item) => item,
            None => match self.pull()? {
                Ok(item) => item,
                Err(e) => return Some(Err(e)),
            },
        };
        let mut tile = Tile::new(tile_id);
        tile.push(key, source, &first);
        loop {
            match self.pull() {
                None => break,
                Some(Err(e)) => return Some(Err(e)),
                Some(Ok((id, key, source, v))) if id == tile_id => tile.push(key, source, &v),
                Some(Ok(item)) => {
                    self.next = Some(item);
                    break;
                }
            }
        }
        Some(Ok(tile))
    }
}
