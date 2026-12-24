//! Backend with a plain external merge sort: features collect in a shared in-memory chunk; a full
//! chunk is sorted and written to disk as a run; reading merges the runs and the last chunk.
//!
//! Each feature is written once and read once, with no journal and no compaction.
//!
//! The merge is cut into parts, ranges of groups (tiles) that together cover all keys, so that
//! many threads can merge at once. A sparse index of every run, kept in memory, says where to
//! cut and where a part starts in each run. A single thread merging all runs held back the
//! encoder on large inputs.
//!
//! Memory stays at about twice the budget: one chunk filling and at most one being sorted and
//! written. Writers wait while both are full. The budget counts the 24-byte record of each
//! feature as well as its bytes, and chunks are allocated at full size once and reused, so they
//! never grow by doubling. Before this, a Europe build with a 3 GiB budget peaked at 16 GiB of
//! heap: chunks were larger than the budget and, with fast readers, several were being written
//! at once.
//!
//! Run file record: key (u64 BE), source (u64 BE), length (u32 LE), encoded feature.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use rayon::slice::ParallelSliceMut;

use crate::{Batch, Error};

/// Memory a writer buffers (records and bytes) before handing them to the shared chunk, at most.
/// Smaller budgets get smaller writers: 1/32 of the budget, at least [`MIN_WRITER_BYTES`].
const WRITER_BYTES: usize = 4 << 20;
const MIN_WRITER_BYTES: usize = 256 << 10;
/// Write buffer size of run files.
const IO_BUFFER: usize = 1 << 20;
/// Bytes of a run between two entries of its index. A part reads up to this much too much at
/// each end of each run.
const INDEX_STEP: u64 = 32 << 10;
/// The least a part reads, in total and from each run on average: small parts keep the threads
/// busy to the end, but with many runs they would be mostly seeks and bytes of their neighbours.
const PART_BYTES: usize = 1 << 20;
const PART_BYTES_PER_RUN: usize = 64 << 10;
/// Bytes of a record in a run besides the encoded feature.
const RECORD_HEADER: usize = 20;
/// File listing the runs of a checkpointed store.
const MANIFEST: &str = "manifest";
/// First line of the manifest; bump when the run format changes.
const MANIFEST_VERSION: &str = "rustile-spill 2";

/// One record in a chunk: its sort key and where its bytes are.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rec {
    pub(crate) key: u64,
    pub(crate) source: u64,
    offset: u32,
    len: u32,
}

impl Rec {
    /// The record's bytes in the `data` of its chunk.
    pub(crate) fn bytes<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.offset as usize..][..self.len as usize]
    }

    fn order(&self) -> (u64, u64) {
        (self.key, self.source)
    }
}

/// Records and their encoded features. Offsets are `u32`, so chunks stay below 4 GiB.
#[derive(Debug, Default)]
pub(crate) struct Chunk {
    pub(crate) data: Vec<u8>,
    pub(crate) recs: Vec<Rec>,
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

    pub(crate) fn push(&mut self, key: u64, source: u64, data: &[u8]) {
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

    fn sort(&mut self) {
        self.recs.par_sort_unstable_by_key(Rec::order);
    }

    /// The index the sorted chunk has as a run.
    fn index(&self) -> Vec<IndexEntry> {
        let mut index = Vec::new();
        let mut offset = 0;
        for r in &self.recs {
            if index
                .last()
                .is_none_or(|last: &IndexEntry| offset >= last.offset + INDEX_STEP)
            {
                index.push(IndexEntry { key: r.key, offset });
            }
            offset += RECORD_HEADER as u64 + u64::from(r.len);
        }
        index
    }
}

/// The key and byte offset of a record in a run, one about every [`INDEX_STEP`] bytes from the
/// first record on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexEntry {
    key: u64,
    offset: u64,
}

/// A sorted run on disk.
#[derive(Debug, Clone)]
struct Run {
    path: PathBuf,
    index: Vec<IndexEntry>,
    /// File size.
    len: u64,
}

impl Run {
    /// Where the index is kept once checkpointed.
    fn index_path(&self) -> PathBuf {
        self.path.with_extension("index")
    }

    fn write_index(&self) -> io::Result<()> {
        let bytes: Vec<u8> = self
            .index
            .iter()
            .flat_map(|e| [e.key.to_be_bytes(), e.offset.to_be_bytes()])
            .flatten()
            .collect();
        let mut file = File::create(self.index_path())?;
        file.write_all(&bytes)?;
        file.sync_all()
    }

    fn read_index(&mut self) -> io::Result<()> {
        let bytes = std::fs::read(self.index_path())?;
        let (words, _) = bytes.as_chunks::<8>();
        let (entries, _) = words.as_chunks::<2>();
        self.index = entries
            .iter()
            .map(|&[key, offset]| IndexEntry {
                key: u64::from_be_bytes(key),
                offset: u64::from_be_bytes(offset),
            })
            .collect();
        Ok(())
    }

    /// Appends the records with `keys` to `chunk`.
    fn read(&self, keys: &KeyRange, chunk: &mut Chunk) -> io::Result<()> {
        // Equal keys can start before the entry that has them, so start at a smaller one.
        let first = self.index.partition_point(|e| e.key < keys.from);
        let start = self
            .index
            .get(first.saturating_sub(1))
            .map_or(self.len, |e| e.offset);
        let end = self
            .index
            .get(self.index.partition_point(|e| keys.before_end(e.key)))
            .map_or(self.len, |e| e.offset);
        if start >= end {
            return Ok(());
        }
        let size = (end - start) as usize;
        let mut at = chunk.data.len();
        if at + size > u32::MAX as usize {
            return Err(io::Error::other("over 4 GiB of features in one tile"));
        }
        chunk.data.reserve(size);
        // Opened per read, so that threads don't share a position and hundreds of runs don't
        // need as many open files.
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(start))?;
        if file.take(size as u64).read_to_end(&mut chunk.data)? != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        while at < chunk.data.len() {
            let corrupt = || io::Error::other(format!("corrupt run {}", self.path.display()));
            let header: &[u8; RECORD_HEADER] =
                chunk.data[at..].first_chunk().ok_or_else(corrupt)?;
            let key = u64::from_be_bytes(header[..8].try_into().expect("8 bytes"));
            let source = u64::from_be_bytes(header[8..16].try_into().expect("8 bytes"));
            let len = u32::from_le_bytes(header[16..].try_into().expect("4 bytes"));
            if !keys.before_end(key) {
                break;
            }
            let offset = at + RECORD_HEADER;
            at = offset + len as usize;
            if at > chunk.data.len() {
                return Err(corrupt());
            }
            if key >= keys.from {
                chunk.recs.push(Rec {
                    key,
                    source,
                    offset: offset as u32,
                    len,
                });
            }
        }
        Ok(())
    }
}

/// Keys from `from` up to but not including `to`; without `to`, all from `from` on.
#[derive(Debug, Clone, Copy)]
struct KeyRange {
    from: u64,
    to: Option<u64>,
}

impl KeyRange {
    /// Whether `key` is before the end of the range.
    fn before_end(&self, key: u64) -> bool {
        self.to.is_none_or(|to| key < to)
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
    runs: Mutex<Vec<Run>>,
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
        std::fs::create_dir_all(dir)?;
        let sorter = rayon::ThreadPoolBuilder::new()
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
        for run in self.runs.lock().expect("lock poisoned").iter() {
            File::open(&run.path)?.sync_all()?;
            run.write_index()?;
            let name = run
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("run names are ASCII");
            let _ = writeln!(manifest, "run {name} {} {}", run.len, run.index.len());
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
    /// checkpoint (no manifest, another version, or files of the wrong size).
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
                    let (Some(name), Some(len), Some(entries)) =
                        (parts.next(), number(parts.next()), number(parts.next()))
                    else {
                        return Ok(None);
                    };
                    let mut run = Run {
                        path: dir.join(name),
                        index: Vec::new(),
                        len,
                    };
                    let whole = std::fs::metadata(&run.path).is_ok_and(|m| m.len() == len)
                        && run.read_index().is_ok()
                        && run.index.len() as u64 == entries;
                    if !whole {
                        return Ok(None);
                    }
                    store.runs.lock().expect("lock poisoned").push(run);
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
        // One spill runs at a time, so the number is not taken before the run is added below.
        let number = self.runs.lock().expect("lock poisoned").len();
        let path = self.dir.join(format!("run-{number:05}.bin"));
        let mut out = BufWriter::with_capacity(IO_BUFFER, File::create(&path)?);
        for r in &chunk.recs {
            out.write_all(&r.key.to_be_bytes())?;
            out.write_all(&r.source.to_be_bytes())?;
            out.write_all(&r.len.to_le_bytes())?;
            out.write_all(r.bytes(&chunk.data))?;
        }
        let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        drop_from_cache(&file)?;
        let len = (chunk.data.len() + chunk.recs.len() * RECORD_HEADER) as u64;
        self.disk.fetch_add(len, Ordering::Relaxed);
        self.runs.lock().expect("lock poisoned").push(Run {
            path,
            index: chunk.index(),
            len,
        });
        Ok(())
    }

    /// All records, cut into parts of whole groups of equal `key >> shift`, in key order.
    pub(crate) fn parts(&self, shift: u32) -> Result<SpillParts, Error> {
        let runs = self.runs.lock().expect("lock poisoned").len();
        self.parts_of(shift, PART_BYTES.max(runs * PART_BYTES_PER_RUN))
    }

    /// [`SpillStore::parts`] of about `part_bytes` each; a group larger than that is a part of
    /// its own.
    fn parts_of(&self, shift: u32, part_bytes: usize) -> Result<SpillParts, Error> {
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e.into());
        }
        let mut last = self.take_last();
        last.sort();
        let runs = self.runs.lock().expect("lock poisoned").clone();
        // Every index entry stands for about the same number of bytes.
        let mut groups: Vec<u64> = runs
            .iter()
            .flat_map(|run| &run.index)
            .chain(&last.index())
            .map(|e| e.key >> shift)
            .collect();
        groups.par_sort_unstable();
        let mut cuts: Vec<u64> = groups
            .chunks((part_bytes as u64 / INDEX_STEP).max(1) as usize)
            .map(|c| c[0])
            .collect();
        cuts.dedup();
        Ok(SpillParts {
            data: Arc::new(Sorted { shift, runs, last }),
            cuts: cuts.into_iter(),
            part_bytes,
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

/// The runs and the sorted chunk that stayed in memory.
#[derive(Debug)]
struct Sorted {
    shift: u32,
    runs: Vec<Run>,
    last: Chunk,
}

/// Parts of a store in key order; see [`SpillStore::parts`].
pub(crate) struct SpillParts {
    data: Arc<Sorted>,
    /// The first group of each part left.
    cuts: std::vec::IntoIter<u64>,
    part_bytes: usize,
}

impl SpillParts {
    pub(crate) fn part_bytes(&self) -> usize {
        self.part_bytes
    }
}

impl Iterator for SpillParts {
    type Item = SpillPart;

    fn next(&mut self) -> Option<SpillPart> {
        let shift = self.data.shift;
        let from = self.cuts.next()? << shift;
        let to = self.cuts.as_slice().first().map(|group| group << shift);
        Some(SpillPart {
            data: Arc::clone(&self.data),
            keys: KeyRange { from, to },
        })
    }
}

/// A range of groups, not read yet.
pub(crate) struct SpillPart {
    data: Arc<Sorted>,
    keys: KeyRange,
}

impl SpillPart {
    /// Reads and merges the part's records.
    pub(crate) fn load(&self) -> Result<Batch, Error> {
        let mut chunk = Chunk::default();
        let last = &self.data.last;
        let from = last.recs.partition_point(|r| r.key < self.keys.from);
        for r in &last.recs[from..] {
            if !self.keys.before_end(r.key) {
                break;
            }
            chunk.push(r.key, r.source, r.bytes(&last.data));
        }
        for run in &self.data.runs {
            run.read(&self.keys, &mut chunk)?;
        }
        // The stable sort finds the sorted stretches, one per run, and merges them.
        chunk.recs.sort_by_key(Rec::order);
        Ok(Batch::new(chunk, self.data.shift))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parts of every size, down to one per index entry, give back every record in order, with
    /// whole groups, whether the records are in runs, in memory or in groups larger than a part.
    #[test]
    fn parts_cover_every_record_once() {
        let dir = std::env::temp_dir().join(format!("rustile-parts-{}", std::process::id()));
        let shift = 4;
        // Group 40 alone is far larger than a part. Records are 100 to 163 bytes.
        let key = |i: u64| {
            if i.is_multiple_of(4) {
                (40 << shift) | (i % 3)
            } else {
                i * 7919 % 5000
            }
        };
        let expected: Vec<(u64, u64)> = {
            let mut all: Vec<_> = (0..20_000).map(|i| (key(i), i)).collect();
            all.sort_unstable();
            all
        };
        // Budgets for several runs of several index entries, and for no run at all.
        for (budget, part_bytes) in [
            (300 << 10, 1),
            (300 << 10, 200 << 10),
            (300 << 10, usize::MAX),
            (1 << 30, 1),
        ] {
            let store = SpillStore::create(&dir, budget).unwrap();
            let mut writer = store.writer();
            for i in 0..20_000 {
                writer.add(key(i), i, &vec![i as u8; 100 + (i % 64) as usize]);
            }
            drop(writer);
            let runs = store.runs.lock().unwrap().len();
            assert_eq!(runs > 2, budget < 1 << 20, "{runs} runs");
            let mut got = Vec::new();
            let mut parts = 0;
            let mut last_group = None;
            for part in store.parts_of(shift, part_bytes).unwrap() {
                parts += 1;
                let batch = part.load().unwrap();
                for tile in batch.tiles() {
                    assert!(last_group < Some(tile.tile_id), "whole groups, in order");
                    last_group = Some(tile.tile_id);
                    for (key, source, data) in tile.entries() {
                        assert_eq!(key >> shift, tile.tile_id);
                        assert_eq!(data, vec![source as u8; 100 + (source % 64) as usize]);
                        got.push((key, source));
                    }
                }
            }
            assert_eq!(parts > 1, part_bytes < 1 << 20, "{parts} parts");
            assert_eq!(got, expected);
        }
    }
}
