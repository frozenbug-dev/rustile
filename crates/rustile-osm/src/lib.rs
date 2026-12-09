//! OSM PBF reading, node store and multipolygon assembly.
//!
//! Reading is done in two passes over the file, each decoding blocks in parallel:
//! 1. [`read_nodes_and_relations`]: every node's location goes into a [`NodeStore`]; tagged nodes are handed
//!    to the caller.
//! 2. [`read_ways`]: ways are handed to the caller, which resolves geometry via the store.

use std::path::Path;

use osmpbf::{BlobDecode, BlobReader, Element, PrimitiveBlock};
use rayon::prelude::*;
use rustile_core::{WorldPoint, lon_lat_to_world};

pub use multipolygon::{MemberWay, assemble_multipolygon};
pub use osmpbf::Error;

mod multipolygon;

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

/// Node locations, sorted by id. Coordinates are stored as 1e-7 degrees (16 bytes per node with
/// the id).
///
/// Nodes stay in the chunks they were decoded in (PBF blocks are sorted by id), so building the
/// store copies nothing. Fine for country extracts; the planet will need a memory-mapped dense
/// array (see `PLAN.md`).
#[derive(Debug, Default)]
pub struct NodeStore {
    chunks: Vec<NodeChunk>,
    /// First id of each chunk.
    firsts: Vec<i64>,
    len: usize,
}

/// Nodes of one PBF block, in file order.
#[derive(Debug, Default)]
struct NodeChunk {
    ids: Vec<i64>,
    coords: Vec<[i32; 2]>,
}

impl NodeStore {
    /// Builds the store from decoded blocks. When the blocks are sorted inside and do not overlap
    /// (the usual `Sort.Type_then_ID` files) they are used as they are; otherwise all nodes are
    /// merged and sorted.
    fn from_chunks(mut chunks: Vec<NodeChunk>) -> Self {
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
            firsts: chunks.iter().map(|c| c.ids[0]).collect(),
            len: chunks.iter().map(|c| c.ids.len()).sum(),
            chunks,
        }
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
        let chunk = &self.chunks[self.firsts.partition_point(|&f| f <= id).checked_sub(1)?];
        let i = chunk.ids.binary_search(&id).ok()?;
        let [lon, lat] = chunk.coords[i];
        Some(lon_lat_to_world(
            f64::from(lon) * 1e-7,
            f64::from(lat) * 1e-7,
        ))
    }

    /// `[min_lon, min_lat, max_lon, max_lat]` of all nodes, in degrees.
    #[must_use]
    pub fn bounds(&self) -> Option<[f64; 4]> {
        let (min, max) = self
            .chunks
            .par_iter()
            .flat_map_iter(|c| &c.coords)
            .fold_with(([i32::MAX; 2], [i32::MIN; 2]), |(min, max), c| {
                (
                    [min[0].min(c[0]), min[1].min(c[1])],
                    [max[0].max(c[0]), max[1].max(c[1])],
                )
            })
            .reduce(
                || ([i32::MAX; 2], [i32::MIN; 2]),
                |a, b| {
                    (
                        [a.0[0].min(b.0[0]), a.0[1].min(b.0[1])],
                        [a.1[0].max(b.1[0]), a.1[1].max(b.1[1])],
                    )
                },
            );
        (!self.is_empty()).then(|| [min[0], min[1], max[0], max[1]].map(|v| f64::from(v) * 1e-7))
    }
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

/// Decodes the data blocks of `path` in parallel and collects what `f` returns for each block.
fn par_blocks<R: Send>(
    path: &Path,
    f: impl Fn(&PrimitiveBlock) -> R + Sync,
) -> Result<Vec<R>, Error> {
    BlobReader::from_path(path)?
        .par_bridge()
        .filter_map(|blob| {
            let blob = match blob {
                Ok(blob) => blob,
                Err(e) => return Some(Err(e)),
            };
            match blob.decode() {
                Ok(BlobDecode::OsmData(block)) => Some(Ok(f(&block))),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            }
        })
        .collect()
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
    init: impl Fn() -> S + Sync,
    f: impl Fn(&OsmElement<'_>, &mut S) + Sync,
    finish: impl Fn(S) -> R + Sync,
    keep_relation: impl Fn(&[(&str, &str)]) -> bool + Sync,
) -> Result<Pass1<R>, Error> {
    let blocks = par_blocks(path, |block| {
        let mut state = init();
        let mut nodes = NodeChunk::default();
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
                        relations.push(OsmRelation {
                            id: r.id(),
                            tags: tags.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
                            members,
                        });
                    }
                    return;
                }
                Element::Way(_) => return,
            };
            nodes.ids.push(id);
            nodes.coords.push([lon, lat]);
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
        (nodes, relations, finish(state))
    })?;

    let mut nodes = Vec::with_capacity(blocks.len());
    let mut relations = Vec::new();
    let mut results = Vec::with_capacity(blocks.len());
    for (block_nodes, block_relations, result) in blocks {
        nodes.push(block_nodes);
        relations.extend(block_relations);
        results.push(result);
    }
    relations.sort_unstable_by_key(|r| r.id);
    Ok(Pass1 {
        nodes: NodeStore::from_chunks(nodes),
        results,
        relations,
    })
}

/// Pass 2: calls `f` for every way, tagged or not (untagged ways may be relation members).
///
/// Per-block state works as in [`read_nodes_and_relations`].
pub fn read_ways<S, R: Send>(
    path: &Path,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&OsmElement<'_>, &mut S) + Sync,
    finish: impl Fn(S) -> R + Sync,
) -> Result<Vec<R>, Error> {
    par_blocks(path, |block| {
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
