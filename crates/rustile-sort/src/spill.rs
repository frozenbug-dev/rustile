//! Backend with a plain external merge sort: features collect in a shared in-memory chunk; a full
//! chunk is sorted and written to disk as a run; reading k-way merges the runs and the last chunk.
//!
//! Each feature is written once and read once, with no journal and no compaction.
//!
//! Run file record: key (u64 BE), source (u64 BE), length (u32 LE), encoded feature.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::slice::ParallelSliceMut;

use crate::{Error, Tile, key_tile_id};

/// Bytes a writer buffers before handing its records to the shared chunk.
const WRITER_BYTES: usize = 4 << 20;
/// Read and write buffer size of run files.
const IO_BUFFER: usize = 1 << 20;
/// File listing the runs of a checkpointed store.
const MANIFEST: &str = "manifest";
/// First line of the manifest; bump when the run format changes.
const MANIFEST_VERSION: &str = "rustile-spill 1";

/// One record in a chunk: its sort key and where its bytes are.
#[derive(Debug, Clone, Copy)]
struct Rec {
    key: u64,
    source: u64,
    offset: u32,
    len: u32,
}

impl Rec {
    fn order(&self) -> (u64, u64) {
        (self.key, self.source)
    }
}

/// Records and their encoded features. Offsets are `u32`, so chunks stay below 4 GiB.
#[derive(Debug, Default)]
struct Chunk {
    data: Vec<u8>,
    recs: Vec<Rec>,
}

impl Chunk {
    fn push(&mut self, key: u64, source: u64, data: &[u8]) {
        self.recs.push(Rec {
            key,
            source,
            offset: u32::try_from(self.data.len()).expect("chunk below 4 GiB"),
            len: u32::try_from(data.len()).expect("feature below 4 GiB"),
        });
        self.data.extend_from_slice(data);
    }

    fn append(&mut self, other: &Chunk) {
        let base = u32::try_from(self.data.len()).expect("chunk below 4 GiB");
        self.data.extend_from_slice(&other.data);
        self.recs.extend(other.recs.iter().map(|r| Rec {
            offset: r.offset + base,
            ..*r
        }));
    }

    fn bytes(&self, r: &Rec) -> &[u8] {
        &self.data[r.offset as usize..(r.offset + r.len) as usize]
    }

    fn sort(&mut self) {
        self.recs.par_sort_unstable_by_key(Rec::order);
    }
}

pub(crate) struct SpillStore {
    dir: PathBuf,
    budget: usize,
    pending: Mutex<Chunk>,
    runs: Mutex<Vec<PathBuf>>,
    count: AtomicU64,
    disk: AtomicU64,
    /// First failed run write.
    error: Mutex<Option<io::Error>>,
    /// Checkpointed: the directory outlives the store, for a later [`SpillStore::open`].
    keep: AtomicBool,
}

impl SpillStore {
    /// `budget` is the size of the in-memory chunk in bytes (capped below 4 GiB).
    pub(crate) fn create(dir: &Path, budget: usize) -> Result<Self, Error> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            budget: budget.min(u32::MAX as usize - WRITER_BYTES * 4),
            pending: Mutex::new(Chunk::default()),
            runs: Mutex::new(Vec::new()),
            count: AtomicU64::new(0),
            disk: AtomicU64::new(0),
            error: Mutex::new(None),
            keep: AtomicBool::new(false),
        })
    }

    /// Writes everything to disk, syncs it and records the runs and `meta` in a manifest; the
    /// directory is then kept when the store is dropped. Call after all writers are dropped.
    pub(crate) fn checkpoint(&self, meta: &str) -> Result<(), Error> {
        let last = std::mem::take(&mut *self.pending.lock().expect("lock poisoned"));
        if !last.recs.is_empty() {
            self.spill(last)?;
        }
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e.into());
        }
        let mut manifest = format!(
            "{MANIFEST_VERSION}\ncount {}\ndisk {}\n",
            self.len(),
            self.disk_space()
        );
        for path in self.runs.lock().expect("lock poisoned").iter() {
            let file = File::open(path)?;
            file.sync_all()?;
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("run names are ASCII");
            let _ = writeln!(manifest, "run {name} {}", file.metadata()?.len());
        }
        manifest += "meta\n";
        manifest += meta;
        let tmp = self.dir.join(format!("{MANIFEST}.tmp"));
        let mut file = File::create(&tmp)?;
        file.write_all(manifest.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, self.dir.join(MANIFEST))?;
        self.keep.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Reopens a store checkpointed in `dir`, with its `meta`; `None` when there is no complete
    /// checkpoint (no manifest, another version, or run files of the wrong size).
    pub(crate) fn open(dir: &Path, budget: usize) -> Result<Option<(Self, String)>, Error> {
        let manifest = match std::fs::read_to_string(dir.join(MANIFEST)) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let Some((head, meta)) = manifest.split_once("\nmeta\n") else {
            return Ok(None);
        };
        let mut lines = head.lines();
        if lines.next() != Some(MANIFEST_VERSION) {
            return Ok(None);
        }
        let store = Self::create(dir, budget)?;
        store.keep.store(true, Ordering::Relaxed);
        for line in lines {
            let mut parts = line.split(' ');
            let number = |p: Option<&str>| p.and_then(|n| n.parse::<u64>().ok());
            match parts.next() {
                Some("count") => {
                    let Some(n) = number(parts.next()) else {
                        return Ok(None);
                    };
                    store.count.store(n, Ordering::Relaxed);
                }
                Some("disk") => {
                    let Some(n) = number(parts.next()) else {
                        return Ok(None);
                    };
                    store.disk.store(n, Ordering::Relaxed);
                }
                Some("run") => {
                    let (Some(name), Some(size)) = (parts.next(), number(parts.next())) else {
                        return Ok(None);
                    };
                    let path = dir.join(name);
                    match std::fs::metadata(&path) {
                        Ok(m) if m.len() == size => {}
                        _ => return Ok(None),
                    }
                    store.runs.lock().expect("lock poisoned").push(path);
                }
                _ => return Ok(None),
            }
        }
        Ok(Some((store, meta.to_owned())))
    }

    /// Deletes the store's directory, checkpointed or not.
    pub(crate) fn remove(self) {
        self.keep.store(false, Ordering::Relaxed);
    }

    pub(crate) fn writer(&self) -> SpillWriter<'_> {
        SpillWriter {
            store: self,
            chunk: Chunk::default(),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub(crate) fn disk_space(&self) -> u64 {
        self.disk.load(Ordering::Relaxed)
    }

    /// Moves a writer's records into the shared chunk; spills the chunk when it is full.
    fn take(&self, chunk: &Chunk) {
        if chunk.recs.is_empty() {
            return;
        }
        self.count
            .fetch_add(chunk.recs.len() as u64, Ordering::Relaxed);
        let full = {
            let mut pending = self.pending.lock().expect("lock poisoned");
            pending.append(chunk);
            (pending.data.len() >= self.budget).then(|| std::mem::take(&mut *pending))
        };
        if let Some(full) = full
            && let Err(e) = self.spill(full)
        {
            self.error.lock().expect("lock poisoned").get_or_insert(e);
        }
    }

    fn spill(&self, mut chunk: Chunk) -> io::Result<()> {
        chunk.sort();
        let path = {
            let mut runs = self.runs.lock().expect("lock poisoned");
            let path = self.dir.join(format!("run-{:05}.bin", runs.len()));
            runs.push(path.clone());
            path
        };
        let mut out = BufWriter::with_capacity(IO_BUFFER, File::create(&path)?);
        for r in &chunk.recs {
            out.write_all(&r.key.to_be_bytes())?;
            out.write_all(&r.source.to_be_bytes())?;
            out.write_all(&r.len.to_le_bytes())?;
            out.write_all(chunk.bytes(r))?;
        }
        out.flush()?;
        self.disk.fetch_add(
            (chunk.data.len() + chunk.recs.len() * 20) as u64,
            Ordering::Relaxed,
        );
        Ok(())
    }

    pub(crate) fn tiles(&self) -> Result<SpillTiles, Error> {
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e.into());
        }
        let mut last = std::mem::take(&mut *self.pending.lock().expect("lock poisoned"));
        last.sort();
        let mut sources = vec![Source::Memory {
            chunk: last,
            next: 0,
        }];
        for path in self.runs.lock().expect("lock poisoned").iter() {
            sources.push(Source::File(BufReader::with_capacity(
                IO_BUFFER,
                File::open(path)?,
            )));
        }

        let mut heads = Vec::with_capacity(sources.len());
        let mut heap = BinaryHeap::with_capacity(sources.len());
        for (i, source) in sources.iter_mut().enumerate() {
            let mut head = Head::default();
            if source.read(&mut head)? {
                heap.push(Reverse((head.key, head.source, i)));
            }
            heads.push(head);
        }
        Ok(SpillTiles {
            sources,
            heads,
            heap,
        })
    }
}

impl Drop for SpillStore {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::Relaxed) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

pub(crate) struct SpillWriter<'a> {
    store: &'a SpillStore,
    chunk: Chunk,
}

impl SpillWriter<'_> {
    pub(crate) fn add(&mut self, key: u64, source: u64, data: &[u8]) {
        self.chunk.push(key, source, data);
        if self.chunk.data.len() >= WRITER_BYTES {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.store.take(&self.chunk);
        self.chunk.data.clear();
        self.chunk.recs.clear();
    }
}

impl Drop for SpillWriter<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// The current record of a source.
#[derive(Debug, Default)]
struct Head {
    key: u64,
    source: u64,
    data: Vec<u8>,
}

enum Source {
    Memory { chunk: Chunk, next: usize },
    File(BufReader<File>),
}

impl Source {
    /// Reads the next record into `head`; `false` at the end.
    fn read(&mut self, head: &mut Head) -> io::Result<bool> {
        match self {
            Self::Memory { chunk, next } => {
                let Some(r) = chunk.recs.get(*next) else {
                    return Ok(false);
                };
                *next += 1;
                head.key = r.key;
                head.source = r.source;
                head.data.clear();
                head.data.extend_from_slice(chunk.bytes(r));
                Ok(true)
            }
            Self::File(file) => {
                let mut fixed = [0u8; 20];
                match file.read_exact(&mut fixed) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
                    Err(e) => return Err(e),
                }
                head.key = u64::from_be_bytes(fixed[..8].try_into().expect("8 bytes"));
                head.source = u64::from_be_bytes(fixed[8..16].try_into().expect("8 bytes"));
                let len = u32::from_le_bytes(fixed[16..].try_into().expect("4 bytes")) as usize;
                head.data.resize(len, 0);
                file.read_exact(&mut head.data)?;
                Ok(true)
            }
        }
    }
}

pub(crate) struct SpillTiles {
    sources: Vec<Source>,
    heads: Vec<Head>,
    /// `(key, source, source index)` of each source's current record.
    heap: BinaryHeap<Reverse<(u64, u64, usize)>>,
}

impl SpillTiles {
    /// Appends the smallest record to `tile` and advances its source.
    fn pop_into(&mut self, tile: &mut Tile) -> io::Result<()> {
        let Reverse((_, _, i)) = self.heap.pop().expect("caller checked");
        tile.push(self.heads[i].key, self.heads[i].source, &self.heads[i].data);
        if self.sources[i].read(&mut self.heads[i])? {
            self.heap
                .push(Reverse((self.heads[i].key, self.heads[i].source, i)));
        }
        Ok(())
    }
}

impl Iterator for SpillTiles {
    type Item = Result<Tile, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let &Reverse((key, _, _)) = self.heap.peek()?;
        let tile_id = key_tile_id(key);
        let mut tile = Tile::new(tile_id);
        while let Some(&Reverse((key, _, _))) = self.heap.peek()
            && key_tile_id(key) == tile_id
        {
            if let Err(e) = self.pop_into(&mut tile) {
                return Some(Err(e.into()));
            }
        }
        Some(Ok(tile))
    }
}
