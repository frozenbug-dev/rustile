//! Reading OSM elements into the pipeline: three passes over nodes, ways and relations.

use std::cell::OnceCell;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;
use rustile_core::{
    ElementKind, GeomKind, Profile, Progress, RelationRef, SourceFeature, SourceGeometry,
    WorldPoint, lon_lat_to_world,
};
use rustile_geom::{
    Polygon, WORLD_METERS, WorldGeom, line_length, point_on_surface, polygons_area,
};
use rustile_osm::{
    MemberBuf, MemberKind, MemberWay, MemberWays, MemberWaysWriter, NodeStore, NodeStoreKind,
    OsmElement, OsmGeometry, OsmRelation, assemble_multipolygon, read_nodes_and_relations,
    read_ways,
};
use tracing::info;

use crate::progress::{Unit, report};
use rustile_sort::{FeatureStore, Writer};

use crate::pipeline::{Geometry, Renderer};
use crate::state::State;

/// Reads `path` and renders every feature the profile emits into `store`. Returns the
/// `[min_lon, min_lat, max_lon, max_lat]` bounds of the data.
///
/// With `state`, also stores the nodes, ways and kept relations there for later updates.
pub(crate) fn read<P: Profile>(
    path: &Path,
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    node_store: &NodeStoreKind,
    tmp_dir: &Path,
    state: Option<&State>,
) -> Result<Option<[f64; 4]>> {
    let t = Instant::now();
    let progress = Progress::default();
    let pass1 = report(
        "pass 1: nodes and relations",
        Unit::Bytes,
        &progress,
        || {
            read_nodes_and_relations(
                path,
                &progress,
                node_store,
                || store.writer(),
                |n, out| process_node(renderer, n, out),
                drop,
                |tags| renderer.profile.keep_relation(tags),
            )
        },
    )
    .with_context(|| format!("reading nodes from {}", path.display()))?;
    let nodes = pass1.nodes;
    let relations = pass1.relations;
    info!(
        nodes = nodes.len(),
        relations = relations.len(),
        features = store.len(),
        elapsed = ?t.elapsed(),
        "pass 1: nodes and relations"
    );
    if let Some(state) = state {
        let t = Instant::now();
        state.write_nodes(&nodes)?;
        let mut batch = state.batch();
        for rel in &relations {
            batch.put_relation(rel);
        }
        batch.commit()?;
        info!(elapsed = ?t.elapsed(), "state: nodes and relations stored");
    }

    let t = Instant::now();
    let before = store.len();
    let index = MemberIndex::new(&relations);
    let member_writer = MemberWaysWriter::create(tmp_dir)
        .with_context(|| format!("creating member way storage in {}", tmp_dir.display()))?;
    let progress = Progress::default();
    let blocks = report("pass 2: ways", Unit::Bytes, &progress, || {
        read_ways(
            path,
            &progress,
            || {
                (
                    store.writer(),
                    MemberBuf::default(),
                    state.map(State::batch),
                )
            },
            |w, (out, members, batch)| {
                // Every way, also untagged ones: a relation may take them up later.
                if let (Some(batch), OsmGeometry::Way { refs }) = (batch, &w.geometry) {
                    batch.put_way(w.id, refs, w.tags);
                }
                process_way(renderer, w, &nodes, &index, &relations, out, members);
            },
            |(_, members, batch)| {
                member_writer.append(&members)?;
                if let Some(batch) = batch {
                    batch.commit().map_err(std::io::Error::other)?;
                }
                Ok(())
            },
        )
    })
    .with_context(|| format!("reading ways from {}", path.display()))?;
    blocks
        .into_iter()
        .collect::<std::io::Result<()>>()
        .context("writing member ways or storing ways")?;
    let members = member_writer.finish().context("mapping member ways")?;
    info!(features = store.len() - before, member_ways = members.len(), elapsed = ?t.elapsed(), "pass 2: ways");

    let t = Instant::now();
    let before = store.len();
    let areas: Vec<&OsmRelation> = relations.iter().filter(|r| is_area_relation(r)).collect();
    let progress = Progress::new(areas.len() as u64);
    report("pass 3: relations", Unit::Count, &progress, || {
        areas.par_iter().for_each_init(
            || store.writer(),
            |out, rel| {
                process_relation(renderer, rel, &members, &nodes, out);
                progress.add(1);
            },
        );
    });
    info!(features = store.len() - before, elapsed = ?t.elapsed(), "pass 3: relations");

    Ok(nodes.bounds())
}

pub(crate) fn is_area_relation(rel: &OsmRelation) -> bool {
    matches!(rel.tag("type"), Some("multipolygon" | "boundary"))
}

/// Way id → `(relation index, member index)` of the kept relations it belongs to.
///
/// One flat array sorted by way id (16 bytes per membership, no allocation per way): on the
/// planet this indexes tens of millions of member ways.
pub(crate) struct MemberIndex {
    entries: Vec<(i64, u32, u32)>,
}

impl MemberIndex {
    pub(crate) fn new(relations: &[OsmRelation]) -> Self {
        let mut entries: Vec<(i64, u32, u32)> = relations
            .par_iter()
            .enumerate()
            .flat_map_iter(|(r, rel)| {
                rel.members
                    .iter()
                    .enumerate()
                    .filter(|(_, member)| member.kind == MemberKind::Way)
                    .map(move |(m, member)| (member.id, r as u32, m as u32))
            })
            .collect();
        entries.par_sort_unstable();
        Self { entries }
    }

    /// `(relation index, member index)` pairs of way `id`, in relation order.
    fn get(&self, id: i64) -> impl Iterator<Item = (u32, u32)> + Clone + '_ {
        let start = self.entries.partition_point(|e| e.0 < id);
        self.entries[start..]
            .iter()
            .take_while(move |e| e.0 == id)
            .map(|&(_, r, m)| (r, m))
    }
}

pub(crate) fn process_node<P: Profile>(
    renderer: &Renderer<'_, P>,
    node: &OsmElement<'_>,
    out: &mut Writer<'_>,
) {
    let OsmGeometry::Node { lon, lat } = node.geometry else {
        return;
    };
    let source = SourceFeature::new(ElementKind::Node, node.id, node.tags, false);
    let geometry = NodeGeometry(lon_lat_to_world(lon, lat));
    renderer.process(&source, &geometry, out);
}

pub(crate) fn process_way<P: Profile>(
    renderer: &Renderer<'_, P>,
    way: &OsmElement<'_>,
    store: &NodeStore,
    index: &MemberIndex,
    relations: &[OsmRelation],
    out: &mut Writer<'_>,
    members: &mut MemberBuf,
) {
    let OsmGeometry::Way { refs } = way.geometry else {
        return;
    };
    let memberships = index.get(way.id);
    if way.tags.is_empty() && memberships.clone().next().is_none() {
        return;
    }
    let closed = refs.len() >= 4 && refs.first() == refs.last();
    let geometry = WayGeometry {
        refs,
        store,
        closed,
        points: OnceCell::new(),
    };

    let parents: Vec<RelationRef<'_>> = memberships
        .clone()
        .map(|(r, m)| {
            let rel = &relations[r as usize];
            RelationRef {
                id: rel.id,
                role: &rel.members[m as usize].role,
                tags: &rel.tags,
            }
        })
        .collect();

    if !way.tags.is_empty() {
        let source = SourceFeature {
            source: "osm",
            kind: ElementKind::Way,
            id: way.id,
            tags: way.tags,
            closed,
            relations: &parents,
            geometry: &geometry,
        };
        renderer.process(&source, &geometry, out);
    }

    let is_area_member = memberships
        .clone()
        .any(|(r, _)| is_area_relation(&relations[r as usize]));
    if is_area_member && !refs.is_empty() {
        members.push(way.id, refs);
    }
}

pub(crate) fn process_relation<P: Profile>(
    renderer: &Renderer<'_, P>,
    rel: &OsmRelation,
    members: &MemberWays,
    nodes: &NodeStore,
    out: &mut Writer<'_>,
) {
    let tags: Vec<(&str, &str)> = rel.tags.iter().map(|(k, v)| (&**k, &**v)).collect();
    let geometry = RelationGeometry {
        rel,
        members,
        nodes,
        polygons: OnceCell::new(),
    };
    let source = SourceFeature {
        source: "osm",
        kind: ElementKind::Relation,
        id: rel.id,
        tags: &tags,
        closed: true,
        relations: &[],
        geometry: &geometry,
    };
    renderer.process(&source, &geometry, out);
}

struct NodeGeometry(WorldPoint);

impl SourceGeometry for NodeGeometry {
    fn area(&self) -> f64 {
        0.0
    }
    fn length(&self) -> f64 {
        0.0
    }
}

impl Geometry for NodeGeometry {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
        (kind == GeomKind::Point).then_some(WorldGeom::Point(self.0))
    }
}

struct WayGeometry<'a> {
    refs: &'a [i64],
    store: &'a NodeStore,
    closed: bool,
    points: OnceCell<Vec<WorldPoint>>,
}

impl WayGeometry<'_> {
    fn points(&self) -> &Vec<WorldPoint> {
        self.points.get_or_init(|| {
            self.refs
                .iter()
                .filter_map(|id| self.store.get(*id))
                .collect()
        })
    }

    fn polygons(&self) -> Option<Vec<Polygon>> {
        (self.closed && self.points().len() >= 4).then(|| vec![vec![self.points().clone()]])
    }
}

impl SourceGeometry for WayGeometry<'_> {
    fn area(&self) -> f64 {
        self.polygons()
            .map_or(0.0, |p| polygons_area(&p) * WORLD_METERS * WORLD_METERS)
    }
    fn length(&self) -> f64 {
        line_length(self.points()) * WORLD_METERS
    }
}

impl Geometry for WayGeometry<'_> {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
        match kind {
            GeomKind::Line => Some(self.points().clone())
                .filter(|p| p.len() >= 2)
                .map(WorldGeom::Line),
            GeomKind::Polygon => self.polygons().map(WorldGeom::Polygons),
            GeomKind::Point => self
                .polygons()
                .and_then(|p| point_on_surface(&p))
                .map(WorldGeom::Point),
        }
    }
}

struct RelationGeometry<'a> {
    rel: &'a OsmRelation,
    members: &'a MemberWays,
    nodes: &'a NodeStore,
    polygons: OnceCell<Vec<Polygon>>,
}

impl RelationGeometry<'_> {
    fn polygons(&self) -> &Vec<Polygon> {
        self.polygons.get_or_init(|| {
            let ways: Vec<MemberWay> = self
                .rel
                .members
                .iter()
                .filter(|m| m.kind == MemberKind::Way)
                .filter_map(|m| {
                    let refs: Vec<i64> = self.members.get(m.id)?.collect();
                    Some(MemberWay {
                        first: *refs.first()?,
                        last: *refs.last()?,
                        coords: refs.iter().filter_map(|&id| self.nodes.get(id)).collect(),
                    })
                })
                .collect();
            let ways: Vec<&MemberWay> = ways.iter().collect();
            assemble_multipolygon(&ways)
        })
    }
}

impl SourceGeometry for RelationGeometry<'_> {
    fn area(&self) -> f64 {
        polygons_area(self.polygons()) * WORLD_METERS * WORLD_METERS
    }
    fn length(&self) -> f64 {
        0.0
    }
}

impl Geometry for RelationGeometry<'_> {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
        let polygons = self.polygons();
        if polygons.is_empty() {
            return None;
        }
        match kind {
            GeomKind::Polygon => Some(WorldGeom::Polygons(polygons.clone())),
            GeomKind::Point => point_on_surface(polygons).map(WorldGeom::Point),
            GeomKind::Line => None,
        }
    }
}
