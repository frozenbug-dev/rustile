//! OSM PBF reading, node store and multipolygon assembly.
//!
//! Reading is done in two passes over the file, each decoding blocks in parallel:
//! 1. [`read_nodes_and_relations`]: every node's location goes into a [`NodeStore`]; tagged nodes are handed
//!    to the caller.
//! 2. [`read_ways`]: ways are handed to the caller, which resolves geometry via the store.

use std::path::Path;

pub use members::{MemberBuf, MemberWays, MemberWaysWriter};
pub use multipolygon::{MemberWay, assemble_multipolygon};
pub use nodes::{NodeStore, NodeStoreKind};
pub use osmpbf::Error;
use osmpbf::{BlobDecode, BlobReader, Element, PrimitiveBlock};
use rayon::prelude::*;
use rustile_core::Progress;

use nodes::{Dense, NodeChunk, merge_bounds};

mod members;
mod multipolygon;
mod nodes;

#[cfg(test)]
mod tests;

/// A tagged OSM element as read from the file.
#[derive(Debug)]
pub struct OsmElement<'a> {
    pub id: i64,
    pub tags: &'a [(&'a str, &'a str)],
    pub geometry: OsmGeometry<'a>,
}

#[derive(Debug)]
pub enum OsmGeometry<'a> {
    /// Longitude and latitude in degrees.
    Node { lon: f64, lat: f64 },
    /// Node ids of the way, in order.
    Way { refs: &'a [i64] },
}

/// `[min_lon, min_lat, max_lon, max_lat]` from the file header, when the file declares a bbox.
///
/// # Errors
/// When the file cannot be read or its header block cannot be decoded.
pub fn header_bounds(path: &Path) -> Result<Option<[f64; 4]>, Error> {
    for blob in BlobReader::from_path(path)? {
        if let BlobDecode::OsmHeader(header) = blob?.decode()? {
            return Ok(header.bbox().map(|b| [b.left, b.bottom, b.right, b.top]));
        }
    }
    Ok(None)
}

/// Where the file's data comes from, for applying later changes: the replication base URL,
/// sequence number and timestamp (seconds) in the header, when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replication {
    pub base_url: String,
    pub sequence: i64,
    pub timestamp: Option<i64>,
}

/// The replication fields of the file header (as Geofabrik extracts carry them).
///
/// # Errors
/// When the file cannot be read or its header block cannot be decoded.
pub fn header_replication(path: &Path) -> Result<Option<Replication>, Error> {
    for blob in BlobReader::from_path(path)? {
        if let BlobDecode::OsmHeader(header) = blob?.decode()? {
            return Ok(header
                .osmosis_replication_base_url()
                .zip(header.osmosis_replication_sequence_number())
                .map(|(url, sequence)| Replication {
                    base_url: url.trim_end_matches('/').to_owned(),
                    sequence,
                    timestamp: header.osmosis_replication_timestamp(),
                }));
        }
    }
    Ok(None)
}

/// Decodes the data blocks of `path` in parallel and collects what `f` returns for each block.
/// `progress` reaches the file offset of each block read, out of the file size.
fn par_blocks<R: Send>(
    path: &Path,
    progress: &Progress,
    f: impl Fn(&PrimitiveBlock) -> R + Sync,
) -> Result<Vec<R>, Error> {
    progress.set_total(std::fs::metadata(path)?.len());
    let result = BlobReader::from_path(path)?
        .par_bridge()
        .filter_map(|blob| {
            let blob = match blob {
                Ok(blob) => blob,
                Err(e) => return Some(Err(e)),
            };
            if let Some(offset) = blob.offset() {
                progress.reach(offset.0);
            }
            match blob.decode() {
                Ok(BlobDecode::OsmData(block)) => Some(Ok(f(&block))),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            }
        })
        .collect();
    let (_, total) = progress.get();
    progress.reach(total);
    result
}

/// A relation kept in pass 1, with owned tags and members.
#[derive(Debug, Clone)]
pub struct OsmRelation {
    pub id: i64,
    pub tags: Vec<(Box<str>, Box<str>)>,
    pub members: Vec<Member>,
}

impl OsmRelation {
    #[must_use]
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| &**k == key)
            .map(|(_, v)| &**v)
    }
}

/// A relation member.
#[derive(Debug, Clone)]
pub struct Member {
    pub kind: MemberKind,
    pub id: i64,
    pub role: Box<str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Node,
    Way,
    Relation,
}

/// Output of pass 1.
#[derive(Debug)]
pub struct Pass1<R> {
    pub nodes: NodeStore,
    /// What `finish` returned for each block.
    pub results: Vec<R>,
    /// Relations `keep_relation` accepted, sorted by id.
    pub relations: Vec<OsmRelation>,
}

/// Pass 1: stores all node locations, calls `f` for every tagged node, and keeps the relations
/// `keep_relation` accepts.
///
/// Blocks are decoded in parallel. Each block gets fresh state from `init`, which `f` updates and
/// `finish` turns into the block's result.
pub fn read_nodes_and_relations<S, R: Send>(
    path: &Path,
    progress: &Progress,
    store: &NodeStoreKind,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&OsmElement<'_>, &mut S) + Sync,
    finish: impl Fn(S) -> R + Sync,
    keep_relation: impl Fn(&[(&str, &str)]) -> bool + Sync,
) -> Result<Pass1<R>, Error> {
    let dense = match store {
        NodeStoreKind::Sorted => None,
        NodeStoreKind::Dense(dir) => Some(Dense::create(dir)?),
    };
    let blocks = par_blocks(path, progress, |block| {
        let mut state = init();
        let mut nodes = NodeChunk::default();
        let mut count = 0usize;
        let mut bounds: Option<[i32; 4]> = None;
        let mut bad_id = None;
        let mut relations = Vec::new();
        block.for_each_element(|element| {
            let (id, lon, lat, tags): (i64, i32, i32, Vec<(&str, &str)>) = match element {
                Element::DenseNode(n) => (
                    n.id(),
                    n.decimicro_lon(),
                    n.decimicro_lat(),
                    n.tags().collect(),
                ),
                Element::Node(n) => (
                    n.id(),
                    n.decimicro_lon(),
                    n.decimicro_lat(),
                    n.tags().collect(),
                ),
                Element::Relation(r) => {
                    let tags: Vec<(&str, &str)> = r.tags().collect();
                    if keep_relation(&tags) {
                        relations.push(owned_relation(&r, &tags));
                    }
                    return;
                }
                Element::Way(_) => return,
            };
            count += 1;
            bounds = merge_bounds(bounds, Some([lon, lat, lon, lat]));
            if let Some(dense) = &dense {
                if let Err(id) = dense.set(id, [lon, lat]) {
                    bad_id.get_or_insert(id);
                }
            } else {
                nodes.ids.push(id);
                nodes.coords.push([lon, lat]);
            }
            if !tags.is_empty() {
                let element = OsmElement {
                    id,
                    tags: &tags,
                    geometry: OsmGeometry::Node {
                        lon: f64::from(lon) * 1e-7,
                        lat: f64::from(lat) * 1e-7,
                    },
                };
                f(&element, &mut state);
            }
        });
        let block_nodes = BlockNodes {
            chunk: nodes,
            count,
            bounds,
            bad_id,
        };
        (block_nodes, relations, finish(state))
    })?;

    let mut chunks = Vec::with_capacity(blocks.len());
    let mut count = 0;
    let mut bounds = None;
    let mut relations = Vec::new();
    let mut results = Vec::with_capacity(blocks.len());
    for (block_nodes, block_relations, result) in blocks {
        if let Some(id) = block_nodes.bad_id {
            return Err(std::io::Error::other(format!(
                "node id {id} does not fit the dense node store"
            ))
            .into());
        }
        count += block_nodes.count;
        bounds = merge_bounds(bounds, block_nodes.bounds);
        chunks.push(block_nodes.chunk);
        relations.extend(block_relations);
        results.push(result);
    }
    relations.sort_unstable_by_key(|r| r.id);
    Ok(Pass1 {
        nodes: match dense {
            Some(dense) => NodeStore::dense(dense, count, bounds),
            None => NodeStore::sorted(chunks, bounds),
        },
        results,
        relations,
    })
}

fn owned_relation(r: &osmpbf::Relation<'_>, tags: &[(&str, &str)]) -> OsmRelation {
    let members = r
        .members()
        .map(|m| Member {
            kind: match m.member_type {
                osmpbf::RelMemberType::Node => MemberKind::Node,
                osmpbf::RelMemberType::Way => MemberKind::Way,
                osmpbf::RelMemberType::Relation => MemberKind::Relation,
            },
            id: m.member_id,
            role: m.role().unwrap_or_default().into(),
        })
        .collect();
    OsmRelation {
        id: r.id(),
        tags: tags.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
        members,
    }
}

/// Nodes of one block: kept for a sorted store, only counted for a dense one.
struct BlockNodes {
    chunk: NodeChunk,
    count: usize,
    bounds: Option<[i32; 4]>,
    /// First id the dense store could not hold.
    bad_id: Option<i64>,
}

/// Pass 2: calls `f` for every way, tagged or not (untagged ways may be relation members).
///
/// Per-block state works as in [`read_nodes_and_relations`].
pub fn read_ways<S, R: Send>(
    path: &Path,
    progress: &Progress,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&OsmElement<'_>, &mut S) + Sync,
    finish: impl Fn(S) -> R + Sync,
) -> Result<Vec<R>, Error> {
    par_blocks(path, progress, |block| {
        let mut state = init();
        let mut refs: Vec<i64> = Vec::new();
        block.for_each_element(|element| {
            let Element::Way(way) = element else {
                return;
            };
            let tags: Vec<(&str, &str)> = way.tags().collect();
            refs.clear();
            refs.extend(way.refs());
            let element = OsmElement {
                id: way.id(),
                tags: &tags,
                geometry: OsmGeometry::Way { refs: &refs },
            };
            f(&element, &mut state);
        });
        finish(state)
    })
}
