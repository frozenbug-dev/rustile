//! The packed node store: node locations delta-coded in groups of 64 ids, in a memory-mapped
//! file written once during pass 1.
//!
//! Each decoded PBF block becomes one *segment*: the block's nodes, sorted by id, split into
//! groups of [`GROUP`] consecutive ids. A group stores a bitmap of the ids present, the first
//! node's coordinates and, for the others, zigzag varints of the difference to the previous node
//! (per axis, in 1e-7 degrees). A lookup finds the segment by binary search, the group by binary
//! search inside it, and decodes at most 63 varint pairs.
//!
//! Measured on Europe (3.9 billion nodes): about 4.5 bytes of deltas per node plus 24 bytes per
//! non-empty group, against 16 bytes per node for the sorted store and an 8-byte slot per
//! possible id (about 110 GB of sparse file, nearly all touched) for the dense store. Plain
//! frame-of-reference bit packing does worse (about 5 bytes per node): consecutive ids
//! interleave nodes of uploads made at the same time far apart, so a group's span is often a
//! whole continent while each step between neighbours is small.
//!
//! The file is written sequentially, so the OS can page it out and in when it does not fit in
//! memory; it does not count against the heap.
//!
//! Segment layout (little endian): `groups: u32`, `payload bytes: u32`, then per group
//! `[group - first group: u32, payload offset: u32, bitmap: u64, lon: i32, lat: i32]`, then the
//! payload of varints. The segment index stays on the heap.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use memmap2::Mmap;

/// Ids per group: one `u64` bitmap.
const GROUP: i64 = 64;
const SEGMENT_HEADER: usize = 8;
const GROUP_HEADER: usize = 24;

/// Where a segment is and which ids it covers.
#[derive(Debug, Clone, Copy)]
struct Segment {
    first: i64,
    last: i64,
    offset: u64,
}

/// Collects segments from many threads into `nodes.bin`.
#[derive(Debug)]
pub(crate) struct PackedWriter {
    path: PathBuf,
    inner: Mutex<WriterInner>,
}

#[derive(Debug)]
struct WriterInner {
    file: BufWriter<File>,
    len: u64,
    segments: Vec<Segment>,
    count: usize,
}

impl PackedWriter {
    pub(crate) fn create(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("nodes.bin");
        // Readable too: `finish` maps the same handle.
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        Ok(Self {
            path,
            inner: Mutex::new(WriterInner {
                file: BufWriter::with_capacity(1 << 20, file),
                len: 0,
                segments: Vec::new(),
                count: 0,
            }),
        })
    }

    /// Encodes and appends one block's nodes (`[lon, lat]` in 1e-7 degrees), in any order. Of
    /// repeated ids, the first is kept.
    pub(crate) fn append(&self, ids: &[i64], coords: &[[i32; 2]]) -> io::Result<()> {
        let mut nodes: Vec<(i64, [i32; 2])> =
            ids.iter().copied().zip(coords.iter().copied()).collect();
        if !nodes.is_sorted_by(|a, b| a.0 < b.0) {
            // Stable, so that the first of repeated ids stays first.
            nodes.sort_by_key(|n| n.0);
            nodes.dedup_by_key(|n| n.0);
        }
        let mut bytes = Vec::new();
        let mut segments = Vec::new();
        let mut rest = &nodes[..];
        while !rest.is_empty() {
            let offset = bytes.len() as u64;
            let n = encode_segment(rest, &mut bytes);
            segments.push(Segment {
                first: rest[0].0,
                last: rest[n - 1].0,
                offset,
            });
            rest = &rest[n..];
        }
        if segments.is_empty() {
            return Ok(());
        }
        let mut inner = self.inner.lock().expect("lock poisoned");
        inner.file.write_all(&bytes)?;
        let base = inner.len;
        inner.len += bytes.len() as u64;
        inner.count += nodes.len();
        inner.segments.extend(segments.into_iter().map(|s| Segment {
            offset: s.offset + base,
            ..s
        }));
        Ok(())
    }

    /// Finishes writing and maps the file. Fails when two blocks' id ranges overlap: the packed
    /// store needs a file sorted by id, as planet files and Geofabrik extracts are.
    pub(crate) fn finish(self) -> io::Result<Packed> {
        let mut inner = self.inner.into_inner().expect("lock poisoned");
        let mut segments = std::mem::take(&mut inner.segments);
        segments.sort_unstable_by_key(|s| s.first);
        if let Some(w) = segments.windows(2).find(|w| w[0].last >= w[1].first) {
            return Err(io::Error::other(format!(
                "nodes are not sorted by id (blocks overlap around node {}); use `--nodes sorted`",
                w[1].first
            )));
        }
        let file = inner
            .file
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        // SAFETY: the file is ours (a temporary file we just wrote) and nobody modifies it
        // while it is mapped.
        let map = unsafe { Mmap::map(&file)? };
        Ok(Packed {
            path: self.path,
            map,
            firsts: segments.iter().map(|s| s.first).collect(),
            segments,
            count: inner.count,
        })
    }
}

/// Encodes a segment of `nodes` (sorted by id, unique) into `out`; returns how many nodes it
/// took. A segment ends early when its groups would no longer fit a `u32` offset from its first.
fn encode_segment(nodes: &[(i64, [i32; 2])], out: &mut Vec<u8>) -> usize {
    let first_group = nodes[0].0.div_euclid(GROUP);
    let mut headers = Vec::new();
    let mut payload = Vec::new();
    let mut taken = 0;
    while taken < nodes.len() {
        let group = nodes[taken].0.div_euclid(GROUP);
        let Ok(rel) = u32::try_from(group - first_group) else {
            break;
        };
        let (_, base) = nodes[taken];
        let offset = u32::try_from(payload.len()).expect("segment payload below 4 GiB");
        let mut bitmap = 0u64;
        let mut prev = base;
        while taken < nodes.len() && nodes[taken].0.div_euclid(GROUP) == group {
            let (id, c) = nodes[taken];
            if bitmap != 0 {
                push_varint(&mut payload, i64::from(c[0]) - i64::from(prev[0]));
                push_varint(&mut payload, i64::from(c[1]) - i64::from(prev[1]));
            }
            bitmap |= 1 << id.rem_euclid(GROUP);
            prev = c;
            taken += 1;
        }
        headers.extend_from_slice(&rel.to_le_bytes());
        headers.extend_from_slice(&offset.to_le_bytes());
        headers.extend_from_slice(&bitmap.to_le_bytes());
        headers.extend_from_slice(&base[0].to_le_bytes());
        headers.extend_from_slice(&base[1].to_le_bytes());
    }
    let groups = u32::try_from(headers.len() / GROUP_HEADER).expect("below 2^32 groups");
    out.extend_from_slice(&groups.to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(payload.len())
            .expect("segment payload below 4 GiB")
            .to_le_bytes(),
    );
    out.extend_from_slice(&headers);
    out.extend_from_slice(&payload);
    taken
}

fn push_varint(out: &mut Vec<u8>, delta: i64) {
    let mut v = ((delta << 1) ^ (delta >> 63)) as u64;
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Reads a zigzag varint at `*pos`. The input is our own encoding, so it is well formed.
fn read_varint(bytes: &[u8], pos: &mut usize) -> i64 {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let b = bytes[*pos];
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            break;
        }
        shift += 7;
    }
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn i32_at(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

/// The packed store, read-only. Deletes its file when dropped.
#[derive(Debug)]
pub(crate) struct Packed {
    path: PathBuf,
    map: Mmap,
    segments: Vec<Segment>,
    /// First id of each segment, for the binary search.
    firsts: Vec<i64>,
    count: usize,
}

impl Packed {
    /// Nodes stored (repeated ids counted once per block).
    pub(crate) fn len(&self) -> usize {
        self.count
    }

    /// The segment's group headers and payload.
    fn segment(&self, s: &Segment) -> (&[u8], &[u8]) {
        let bytes = &self.map[s.offset as usize..];
        let groups = u32_at(bytes, 0) as usize;
        let payload = u32_at(bytes, 4) as usize;
        let headers_end = SEGMENT_HEADER + groups * GROUP_HEADER;
        (
            &bytes[SEGMENT_HEADER..headers_end],
            &bytes[headers_end..headers_end + payload],
        )
    }

    /// `[lon, lat]` of node `id` in 1e-7 degrees.
    pub(crate) fn get(&self, id: i64) -> Option<[i32; 2]> {
        let s = &self.segments[self.firsts.partition_point(|&f| f <= id).checked_sub(1)?];
        if id > s.last {
            return None;
        }
        let (headers, payload) = self.segment(s);
        let rel = u32::try_from(id.div_euclid(GROUP) - s.first.div_euclid(GROUP)).ok()?;
        let (mut lo, mut hi) = (0, headers.len() / GROUP_HEADER);
        while lo < hi {
            let mid = usize::midpoint(lo, hi);
            if u32_at(headers, mid * GROUP_HEADER) < rel {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let h = lo * GROUP_HEADER;
        if h >= headers.len() || u32_at(headers, h) != rel {
            return None;
        }
        let bitmap = u64_at(headers, h + 8);
        let bit = id.rem_euclid(GROUP);
        if bitmap >> bit & 1 == 0 {
            return None;
        }
        let mut pos = u32_at(headers, h + 4) as usize;
        let mut c = [
            i64::from(i32_at(headers, h + 16)),
            i64::from(i32_at(headers, h + 20)),
        ];
        for _ in 0..(bitmap & ((1 << bit) - 1)).count_ones() {
            c[0] += read_varint(payload, &mut pos);
            c[1] += read_varint(payload, &mut pos);
        }
        Some([c[0] as i32, c[1] as i32])
    }
}

impl Drop for Packed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rustile-packed-{name}-{}", std::process::id()))
    }

    #[test]
    fn varints_roundtrip() {
        let values = [
            0,
            1,
            -1,
            63,
            -64,
            64,
            1 << 20,
            -(1 << 31),
            (1 << 32) - 1,
            i64::from(i32::MIN) * 2,
        ];
        let mut bytes = Vec::new();
        for &v in &values {
            push_varint(&mut bytes, v);
        }
        let mut pos = 0;
        for &v in &values {
            assert_eq!(read_varint(&bytes, &mut pos), v);
        }
        assert_eq!(pos, bytes.len());
    }

    #[test]
    fn stores_and_finds_nodes() {
        let dir = temp_dir("roundtrip");
        let writer = PackedWriter::create(&dir).unwrap();
        // Two blocks, given out of order; ids sparse, dense, negative, and far apart (more
        // than 2^32 groups, which splits a segment); coordinates at the extremes.
        let a: Vec<i64> = (-200..-130).chain([-1, 0, 63, 64, 1000]).collect();
        let b: Vec<i64> = [5_000, 5_001, 5_063, 5_064, 1 << 40, (1 << 40) + 3, i64::MAX].to_vec();
        let coord = |id: i64| match id.rem_euclid(5) {
            0 => [-1_800_000_000, -900_000_000],
            1 => [1_800_000_000, 900_000_000],
            _ => [(id % 1_000_003) as i32 * 7, -(id % 999_983) as i32],
        };
        let coords = |ids: &[i64]| ids.iter().map(|&i| coord(i)).collect::<Vec<_>>();
        writer.append(&b, &coords(&b)).unwrap();
        writer.append(&[], &[]).unwrap();
        writer.append(&a, &coords(&a)).unwrap();
        let store = writer.finish().unwrap();
        assert_eq!(store.len(), a.len() + b.len());
        for &id in a.iter().chain(&b) {
            assert_eq!(store.get(id), Some(coord(id)), "node {id}");
        }
        for id in [
            -201,
            -129,
            -2,
            1,
            62,
            65,
            999,
            1001,
            4_999,
            5_002,
            5_065,
            1 << 39,
            i64::MIN,
            i64::MAX - 1,
        ] {
            assert_eq!(store.get(id), None, "node {id}");
        }
        drop(store);
        assert!(!dir.join("nodes.bin").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sorts_a_block_and_keeps_the_first_of_repeated_ids() {
        let dir = temp_dir("unsorted");
        let writer = PackedWriter::create(&dir).unwrap();
        writer
            .append(&[7, 3, 7, 5], &[[1, 1], [3, 3], [2, 2], [5, 5]])
            .unwrap();
        let store = writer.finish().unwrap();
        assert_eq!(store.len(), 3);
        assert_eq!(store.get(7), Some([1, 1]));
        assert_eq!(store.get(3), Some([3, 3]));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_overlapping_blocks() {
        let dir = temp_dir("overlap");
        let writer = PackedWriter::create(&dir).unwrap();
        writer.append(&[1, 5], &[[0, 0]; 2]).unwrap();
        writer.append(&[3, 9], &[[0, 0]; 2]).unwrap();
        let err = writer.finish().unwrap_err();
        assert!(err.to_string().contains("--nodes sorted"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
