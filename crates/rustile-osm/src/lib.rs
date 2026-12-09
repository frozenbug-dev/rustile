//! OSM PBF reading, node store and multipolygon assembly.
//!
//! Reading is done in two passes over the file, each decoding blocks in parallel:
//! 1. [`read_nodes`]: every node's location goes into a [`NodeStore`]; tagged nodes are handed
//!    to the caller.
//! 2. [`read_ways`]: ways are handed to the caller, which resolves geometry via the store.

use std::path::Path;

use osmpbf::{BlobDecode, BlobReader, Element, PrimitiveBlock};
use rayon::prelude::*;
use rustile_core::{WorldPoint, lon_lat_to_world};

pub use osmpbf::Error;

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

/// Node locations, sorted by id. Coordinates are stored as 1e-7 degrees (8 bytes per node).
///
/// Fine for country extracts; the planet will need a memory-mapped dense array (see `PLAN.md`).
#[derive(Debug, Default)]
pub struct NodeStore {
    ids: Vec<i64>,
    coords: Vec<[i32; 2]>,
}

impl NodeStore {
    fn from_unsorted(mut nodes: Vec<(i64, [i32; 2])>) -> Self {
        nodes.par_sort_unstable_by_key(|n| n.0);
        let (ids, coords) = nodes.into_iter().unzip();
        Self { ids, coords }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Location of node `id` in world space.
    #[must_use]
    pub fn get(&self, id: i64) -> Option<WorldPoint> {
        let i = self.ids.binary_search(&id).ok()?;
        let [lon, lat] = self.coords[i];
        Some(lon_lat_to_world(
            f64::from(lon) * 1e-7,
            f64::from(lat) * 1e-7,
        ))
    }

    /// `[min_lon, min_lat, max_lon, max_lat]` of all nodes, in degrees.
    #[must_use]
    pub fn bounds(&self) -> Option<[f64; 4]> {
        let (min, max) = self
            .coords
            .par_iter()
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

/// Decodes the data blocks of `path` in parallel and collects what `f` pushes for each block.
fn par_blocks<T: Send>(
    path: &Path,
    f: impl Fn(&PrimitiveBlock, &mut Vec<T>) + Sync,
) -> Result<Vec<T>, Error> {
    let chunks = BlobReader::from_path(path)?
        .par_bridge()
        .map(|blob| {
            let mut out = Vec::new();
            if let BlobDecode::OsmData(block) = blob?.decode()? {
                f(&block, &mut out);
            }
            Ok(out)
        })
        .collect::<Result<Vec<Vec<T>>, Error>>()?;
    Ok(chunks.into_iter().flatten().collect())
}

/// Pass 1: stores all node locations and calls `f` for every tagged node.
pub fn read_nodes<T: Send>(
    path: &Path,
    f: impl Fn(&OsmElement<'_>, &mut Vec<T>) + Sync,
) -> Result<(NodeStore, Vec<T>), Error> {
    let results = par_blocks(path, |block, out: &mut Vec<NodeOrItem<T>>| {
        let mut items = Vec::new();
        block.for_each_element(|element| {
            let (id, lon, lat, element_tags): (i64, i32, i32, Vec<(&str, &str)>) = match element {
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
                Element::Way(_) | Element::Relation(_) => return,
            };
            out.push(NodeOrItem::Node(id, [lon, lat]));
            if !element_tags.is_empty() {
                let element = OsmElement {
                    id,
                    tags: &element_tags,
                    geometry: OsmGeometry::Node {
                        lon: f64::from(lon) * 1e-7,
                        lat: f64::from(lat) * 1e-7,
                    },
                };
                f(&element, &mut items);
            }
        });
        out.extend(items.into_iter().map(NodeOrItem::Item));
    })?;
    let mut nodes = Vec::with_capacity(results.len());
    let mut items = Vec::new();
    for r in results {
        match r {
            NodeOrItem::Node(id, c) => nodes.push((id, c)),
            NodeOrItem::Item(item) => items.push(item),
        }
    }
    Ok((NodeStore::from_unsorted(nodes), items))
}

enum NodeOrItem<T> {
    Node(i64, [i32; 2]),
    Item(T),
}

/// Pass 2: calls `f` for every tagged way.
pub fn read_ways<T: Send>(
    path: &Path,
    f: impl Fn(&OsmElement<'_>, &mut Vec<T>) + Sync,
) -> Result<Vec<T>, Error> {
    par_blocks(path, |block, out| {
        let mut refs: Vec<i64> = Vec::new();
        block.for_each_element(|element| {
            let Element::Way(way) = element else {
                return;
            };
            let tags: Vec<(&str, &str)> = way.tags().collect();
            if tags.is_empty() {
                return;
            }
            refs.clear();
            refs.extend(way.refs());
            let element = OsmElement {
                id: way.id(),
                tags: &tags,
                geometry: OsmGeometry::Way { refs: &refs },
            };
            f(&element, out);
        });
    })
}
