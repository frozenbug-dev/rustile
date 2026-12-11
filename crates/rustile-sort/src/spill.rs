//! Backend with a plain external merge sort: features collect in a shared in-memory chunk; a full
//! chunk is sorted and written to disk as a run; reading k-way merges the runs and the last chunk.
//!
//! Each feature is written once and read once, with no journal and no compaction.
//!
//! Memory stays at about twice the budget: one chunk filling and at most one being sorted and
//! written. Writers wait while both are full. The budget counts the 24-byte record of each
//! feature as well as its bytes, and chunks are allocated at full size once and reused, so they
//! never grow by doubling. Before this, a Europe build with a 3 GiB budget peaked at 16 GiB of
//! heap: chunks were larger than the budget and, with fast readers, several were being written
//! at once.
//!
//! Run file record: key (u64 BE), source (u64 BE), length (u32 LE), encoded feature.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

use rayon::slice::ParallelSliceMut;

use crate::{Error, Tile, key_tile_id};

/// Memory a writer buffers (records and bytes) before handing them to the shared chunk, at most.
/// Smaller budgets get smaller writers: 1/32 of the budget, at least [`MIN_WRITER_BYTES`].
const WRITER_BYTES: usize = 4 << 20;
const MIN_WRITER_BYTES: usize = 256 << 10;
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
    /// A chunk that holds `budget` bytes without growing, however they split between records and
    /// feature bytes. Pages are only resident once written, so the unused half costs nothing.
    fn with_capacity(budget: usize, writer_bytes: usize) -> Self {
        let budget = budget + 2 * writer_bytes;
        Self {
            data: Vec::with_capacity(budget),
            recs: Vec::with_capacity(budget / size_of::<Rec>()),
        }
    }

    /// Memory the chunk uses: feature bytes plus records.
    fn used(&self) -> usize {
        self.data.len() + self.recs.len() * size_of::<Rec>()
    }

    fn clear(&mut self) {
        self.data.clear();
        self.recs.clear();
    }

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

/// Writes a finished run to disk and drops it from the page cache: it is read once, much
/// later, and meanwhile its pages would push out memory-mapped data the build reads at random.
/// On the planet, runs written at 100 MB/s evicted the packed node file during pass 2: 3,700
/// major page faults a second and every thread reclaiming pages.
fn drop_from_cache(file: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // Dirty pages are not dropped: write them first.
        file.sync_data()?;
        // SAFETY: a valid open descriptor; the call only advises the kernel.
        let rc = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
    Ok(())
}

/// The shared chunk and whether another one is being written.
#[derive(Default)]
struct Pending {
    chunk: Chunk,
    spilling: bool,
    /// The last written chunk, emptied, for reuse.
    spare: Option<Chunk>,
}

pub(crate) struct SpillStore {
    dir: PathBuf,
    budget: usize,
    /// What each writer buffers before handing it over.
    writer_bytes: usize,
    pending: Mutex<Pending>,
    /// Signalled when a spill ends.
    spilled: Condvar,
    /// Sorts full chunks while the reading threads, which may be waiting for that sort, keep
    /// their own pool.
    sorter: rayon::ThreadPool,
    runs: Mutex<Vec<PathBuf>>,
    count: AtomicU64,
    disk: AtomicU64,
    /// First failed run write.
    error: Mutex<Option<io::Error>>,
    /// Checkpointed: the directory outlives the store, for a later [`SpillStore::open`].
    keep: AtomicBool,
}

impl SpillStore {
    /// `budget` is the size of the in-memory chunk in bytes, records included (capped below
    /// 4 GiB).
    pub(crate) fn create(dir: &Path, budget: usize) -> Result<Self, Error> {
        Self::with_threads(dir, budget, 0)
    }

    /// Like [`SpillStore::create`], sorting full chunks on `threads` threads (0: one per CPU).
    pub(crate) fn with_threads(dir: &Path, budget: usize, threads: usize) -> Result<Self, Error> {
        std::fs::create_dir_all(dir)?;
        let sorter = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("spill-sort-{i}"))
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            budget: budget.min(u32::MAX as usize - WRITER_BYTES * 4),
            writer_bytes: (budget / 32).clamp(MIN_WRITER_BYTES, WRITER_BYTES),
            pending: Mutex::new(Pending::default()),
            spilled: Condvar::new(),
            sorter,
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
        let mut last = self.take_last();
        if !last.recs.is_empty() {
            self.spill(&mut last)?;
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

    /// Moves a writer's records into the shared chunk; spills the chunk when it is full. Waits
    /// while the shared chunk is full and another one is still being written.
    fn take(&self, chunk: &Chunk) {
        if chunk.recs.is_empty() {
            return;
        }
        self.count
            .fetch_add(chunk.recs.len() as u64, Ordering::Relaxed);
        let full = {
            let mut pending = self.pending.lock().expect("lock poisoned");
            while pending.spilling && pending.chunk.used() + chunk.used() > self.budget {
                pending = self.spilled.wait(pending).expect("lock poisoned");
            }
            pending.chunk.append(chunk);
            if pending.chunk.used() >= self.budget && !pending.spilling {
                pending.spilling = true;
                let fresh = pending
                    .spare
                    .take()
                    .unwrap_or_else(|| Chunk::with_capacity(self.budget, self.writer_bytes));
                Some(std::mem::replace(&mut pending.chunk, fresh))
            } else {
                None
            }
        };
        if let Some(mut full) = full {
            if let Err(e) = self.spill(&mut full) {
                self.error.lock().expect("lock poisoned").get_or_insert(e);
            }
            full.clear();
            let mut pending = self.pending.lock().expect("lock poisoned");
            pending.spilling = false;
            pending.spare = Some(full);
            drop(pending);
            self.spilled.notify_all();
        }
    }

    /// The shared chunk, once writing is done; also frees the spare, which nothing needs any more
    /// (on Europe it held about 3.5 GiB through the whole encode).
    fn take_last(&self) -> Chunk {
        let mut pending = self.pending.lock().expect("lock poisoned");
        pending.spare = None;
        std::mem::take(&mut pending.chunk)
    }

    fn spill(&self, chunk: &mut Chunk) -> io::Result<()> {
        // The sort runs on `sorter`, started from a thread of its own: a reading thread that
        // waited for another pool would meanwhile run queued reading jobs, and one of them could
        // wait in `take` for this very spill to end.
        std::thread::scope(|s| {
            s.spawn(|| self.sorter.install(|| chunk.sort()))
                .join()
                .expect("sorting a chunk panicked");
        });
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
        let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        drop_from_cache(&file)?;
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
        let mut last = self.take_last();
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
        // Records count too: index records carry no bytes, and a writer that only counted bytes
        // kept all of Europe's 1.2 billion `element_tiles` records (28 GB) to itself.
        if self.chunk.used() >= self.store.writer_bytes {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.store.take(&self.chunk);
        self.chunk.clear();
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

impl SpillTiles {
    /// Calls `f` with every record, in `(key, source)` order.
    pub(crate) fn for_each_record<E: From<Error>>(
        mut self,
        mut f: impl FnMut(u64, u64, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        while let Some(Reverse((_, _, i))) = self.heap.pop() {
            let head = &mut self.heads[i];
            f(head.key, head.source, &head.data)?;
            if self.sources[i]
                .read(head)
                .map_err(|e| E::from(Error::from(e)))?
            {
                self.heap.push(Reverse((head.key, head.source, i)));
            }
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
