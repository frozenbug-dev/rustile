//! Node locations: id → coordinates, stored as 1e-7 degrees.
//!
//! Three layouts:
//! - [`NodeStoreKind::Packed`]: delta-coded groups in a memory-mapped file written once (about
//!   4.5 bytes per node plus 24 bytes per group of 64 ids; see `packed.rs`). Right for large
//!   extracts and the planet when memory is short.
//! - [`NodeStoreKind::Sorted`]: the decoded blocks' `(id, coordinates)` arrays, kept on the heap
//!   and searched by id (16 bytes per node). Right for extracts, whose node ids are scattered over
//!   the whole id space.
//! - [`NodeStoreKind::Dense`]: a memory-mapped array indexed by node id (8 bytes per possible id,
//!   about 110 GB of sparse file for today's ids). Right for the planet, where most ids exist; the
//!   OS pages it, so it does not count against the heap. For an extract it would touch most
//!   pages of the file.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use memmap2::MmapMut;
use rayon::prelude::*;
use rustile_core::{WorldPoint, lon_lat_to_world};

use crate::packed::{Packed, PackedWriter};

/// Node ids the dense store can hold (OSM ids are around 1.35e10 in 2026).
const DENSE_CAPACITY: u64 = 1 << 34;
/// Offset that makes every valid coordinate non-zero, so 0 means "missing".
const COORD_OFFSET: i64 = 1_800_000_001;

/// Which layout a [`NodeStore`] uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeStoreKind {
    Sorted,
    /// A file in this directory, deleted when the store is dropped.
    Packed(PathBuf),
    /// A memory-mapped file in this directory, deleted when the store is dropped.
    Dense(PathBuf),
}

/// Nodes of one PBF block, in file order.
#[derive(Debug, Default)]
pub(crate) struct NodeChunk {
    pub(crate) ids: Vec<i64>,
    pub(crate) coords: Vec<[i32; 2]>,
}

/// Node locations, looked up by id.
#[derive(Debug)]
pub struct NodeStore {
    repr: Repr,
    len: usize,
    /// `[min_lon, min_lat, max_lon, max_lat]` in 1e-7 degrees.
    bounds: Option<[i32; 4]>,
}

#[derive(Debug)]
enum Repr {
    Sorted {
        chunks: Vec<NodeChunk>,
        /// First id of each chunk.
        firsts: Vec<i64>,
    },
    Dense(Dense),
    Packed(Packed),
}

impl NodeStore {
    /// Builds a sorted store from decoded blocks. When the blocks are sorted inside and do not
    /// overlap (the usual `Sort.Type_then_ID` files) they are used as they are, with no copy;
    /// otherwise all nodes are merged and sorted.
    pub(crate) fn sorted(mut chunks: Vec<NodeChunk>, bounds: Option<[i32; 4]>) -> Self {
        chunks.retain(|c| !c.ids.is_empty());
        chunks.sort_unstable_by_key(|c| c.ids[0]);
        let sorted = chunks.par_iter().all(|c| c.ids.is_sorted_by(|a, b| a < b))
            && chunks
                .windows(2)
                .all(|w| w[0].ids.last() < w[1].ids.first());
        if !sorted {
            let mut nodes: Vec<(i64, [i32; 2])> = chunks
                .into_iter()
                .flat_map(|c| c.ids.into_iter().zip(c.coords))
                .collect();
            nodes.par_sort_unstable_by_key(|n| n.0);
            nodes.dedup_by_key(|n| n.0);
            let (ids, coords) = nodes.into_iter().unzip();
            chunks = vec![NodeChunk { ids, coords }];
        }
        Self {
            len: chunks.iter().map(|c| c.ids.len()).sum(),
            repr: Repr::Sorted {
                firsts: chunks.iter().map(|c| c.ids[0]).collect(),
                chunks,
            },
            bounds,
        }
    }

    pub(crate) fn packed(packed: Packed, bounds: Option<[i32; 4]>) -> Self {
        Self {
            len: packed.len(),
            repr: Repr::Packed(packed),
            bounds,
        }
    }

    pub(crate) fn dense(dense: Dense, len: usize, bounds: Option<[i32; 4]>) -> Self {
        Self {
            repr: Repr::Dense(dense),
            len,
            bounds,
        }
    }

    /// A sorted store of the given nodes (`[lon, lat]` in 1e-7 degrees), in any order.
    #[must_use]
    pub fn from_nodes(mut nodes: Vec<(i64, [i32; 2])>) -> Self {
        nodes.sort_unstable_by_key(|n| n.0);
        nodes.dedup_by_key(|n| n.0);
        let bounds = nodes
            .iter()
            .fold(None, |b: Option<[i32; 4]>, (_, [lon, lat])| {
                Some(b.map_or([*lon, *lat, *lon, *lat], |b| {
                    [
                        b[0].min(*lon),
                        b[1].min(*lat),
                        b[2].max(*lon),
                        b[3].max(*lat),
                    ]
                }))
            });
        let (ids, coords) = nodes.into_iter().unzip();
        Self::sorted(vec![NodeChunk { ids, coords }], bounds)
    }

    /// Calls `f` with each node's id and `[lon, lat]` in 1e-7 degrees, in id order. `None` for
    /// the dense layout, which does not keep ids.
    pub fn for_each_sorted(&self, mut f: impl FnMut(i64, [i32; 2])) -> Option<()> {
        match &self.repr {
            Repr::Sorted { chunks, .. } => {
                for chunk in chunks {
                    for (&id, &c) in chunk.ids.iter().zip(&chunk.coords) {
                        f(id, c);
                    }
                }
            }
            Repr::Packed(packed) => packed.for_each(f),
            Repr::Dense(_) => return None,
        }
        Some(())
    }

    /// Writes the nodes as a packed file at `path`, for [`crate::PackedNodes::open`]. A packed
    /// store's own file is linked there (or copied, across file systems); a sorted store is
    /// encoded into a new one. The dense layout does not keep ids and is refused.
    ///
    /// # Errors
    /// On I/O errors, and for the dense layout.
    pub fn save_packed(&self, path: &Path) -> io::Result<()> {
        match &self.repr {
            Repr::Packed(packed) => packed.save(path),
            Repr::Sorted { chunks, .. } => {
                let mut tmp = path.as_os_str().to_owned();
                tmp.push(".tmp");
                let tmp = PathBuf::from(tmp);
                let writer = PackedWriter::create(&tmp)?;
                for chunk in chunks {
                    writer.append(&chunk.ids, &chunk.coords)?;
                }
                let packed = writer.finish()?;
                packed.save(path)?;
                drop(packed);
                std::fs::remove_dir_all(&tmp)
            }
            Repr::Dense(_) => Err(io::Error::other(
                "the dense node store does not keep node ids",
            )),
        }
    }

    /// Whether the layout keeps node ids, as [`NodeStore::for_each_sorted`] and
    /// [`NodeStore::save_packed`] need: all but the dense one.
    #[must_use]
    pub fn keeps_ids(&self) -> bool {
        !matches!(self.repr, Repr::Dense(_))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Location of node `id` in world space.
    #[must_use]
    pub fn get(&self, id: i64) -> Option<WorldPoint> {
        let [lon, lat] = match &self.repr {
            Repr::Sorted { chunks, firsts } => {
                let chunk = &chunks[firsts.partition_point(|&f| f <= id).checked_sub(1)?];
                chunk.coords[chunk.ids.binary_search(&id).ok()?]
            }
            Repr::Dense(dense) => dense.get(id)?,
            Repr::Packed(packed) => packed.get(id)?,
        };
        Some(lon_lat_to_world(
            f64::from(lon) * 1e-7,
            f64::from(lat) * 1e-7,
        ))
    }

    /// `[min_lon, min_lat, max_lon, max_lat]` of all nodes, in degrees.
    #[must_use]
    pub fn bounds(&self) -> Option<[f64; 4]> {
        self.bounds.map(|b| b.map(|v| f64::from(v) * 1e-7))
    }
}

/// Merges `[min_lon, min_lat, max_lon, max_lat]` boxes.
pub(crate) fn merge_bounds(a: Option<[i32; 4]>, b: Option<[i32; 4]>) -> Option<[i32; 4]> {
    match (a, b) {
        (Some(a), Some(b)) => Some([
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]),
        (a, b) => a.or(b),
    }
}

/// A memory-mapped array of packed coordinates, indexed by node id.
#[derive(Debug)]
pub(crate) struct Dense {
    map: MmapMut,
    path: PathBuf,
}

impl Dense {
    pub(crate) fn create(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("nodes.bin");
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        // Sparse: only pages that get written take disk space.
        file.set_len(DENSE_CAPACITY * 8)?;
        // SAFETY: the file was just created in our temporary directory and nothing else maps or
        // writes it; all accesses go through the atomics in `slots`.
        let map = unsafe { MmapMut::map_mut(&file)? };
        Ok(Self { map, path })
    }

    // The mapping is page-aligned; see the assertion and SAFETY note.
    #[allow(clippy::cast_ptr_alignment)]
    fn slots(&self) -> &[AtomicU64] {
        let ptr = self.map.as_ptr().cast::<AtomicU64>();
        debug_assert!(ptr.is_aligned());
        // SAFETY: the mapping is page-aligned (so 8-byte aligned) and its length is a multiple
        // of 8; `AtomicU64` has the size and alignment of `u64`; the slice borrows `self`, so the
        // mapping outlives it; every access is atomic, so concurrent writers are sound.
        unsafe { std::slice::from_raw_parts(ptr, self.map.len() / 8) }
    }

    /// Stores a node. Fails for ids outside `0..DENSE_CAPACITY`.
    pub(crate) fn set(&self, id: i64, [lon, lat]: [i32; 2]) -> Result<(), i64> {
        let slot = u64::try_from(id)
            .ok()
            .and_then(|i| self.slots().get(usize::try_from(i).ok()?))
            .ok_or(id)?;
        let lon = (i64::from(lon) + COORD_OFFSET) as u64;
        let lat = (i64::from(lat) + COORD_OFFSET) as u64;
        slot.store((lat << 32) | lon, Ordering::Relaxed);
        Ok(())
    }

    fn get(&self, id: i64) -> Option<[i32; 2]> {
        let v = self
            .slots()
            .get(usize::try_from(id).ok()?)?
            .load(Ordering::Relaxed);
        if v == 0 {
            return None;
        }
        let lon = (v & 0xffff_ffff) as i64 - COORD_OFFSET;
        let lat = (v >> 32) as i64 - COORD_OFFSET;
        Some([lon as i32, lat as i32])
    }
}

impl Drop for Dense {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
