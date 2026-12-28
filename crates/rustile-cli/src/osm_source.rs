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
    Polygon, WORLD_METERS, WorldGeom, line_length, line_middle, point_on_surface, polygons_area,
};
use rustile_osm::{
    MemberBuf, MemberKind, MemberWay, MemberWays, MemberWaysWriter, NodeStore, NodeStoreKind,
    OsmElement, OsmGeometry, OsmRelation, assemble_multipolygon, read_nodes_and_relations,
    read_ways,
};
use rustile_shortbread::is_building;
use tracing::info;

use crate::indoor::{Building, Index, Interiors};
use crate::progress::{Unit, report};
use rustile_sort::{FeatureStore, Writer};

use crate::pipeline::{Geometry, Renderer};
use crate::streets::{Extension, NodeBlock};

/// Reads `path` and renders every feature the profile emits into `store`. Returns the
/// `[min_lon, min_lat, max_lon, max_lat]` bounds of the data.
pub(crate) fn read<P: Profile>(
    path: &Path,
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    node_store: &NodeStoreKind,
    tmp_dir: &Path,
    streets: Option<Extension>,
    interiors: Option<Interiors>,
) -> Result<Option<[f64; 4]>> {
    let ext = streets.as_ref();
    let holding = renderer.holding(interiors.as_ref());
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
                || (store.writer(), NodeBlock::default()),
                |n, (out, nodes)| {
                    process_node(&holding, n, out);
                    if let Some(ext) = ext {
                        ext.node(n, nodes, out);
                    }
                },
                |(_, nodes)| nodes,
                keep_relation(renderer.profile, ext.is_some()),
            )
        },
    )
    .with_context(|| format!("reading nodes from {}", path.display()))?;
    let nodes = pass1.nodes;
    let mut relations = pass1.relations;
    let mut connectivity = rustile_streets::Connectivity::default();
    if let Some(ext) = ext {
        ext.nodes_read(pass1.results);
        connectivity = take_connectivity(&mut relations);
    }
    info!(
        nodes = nodes.len(),
        relations = relations.len(),
        features = store.len(),
        elapsed = ?t.elapsed(),
        "pass 1: nodes and relations"
    );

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
            || (store.writer(), MemberBuf::default(), Extension::block(ext)),
            |w, (out, members, block)| {
                if let Some(ext) = ext {
                    ext.way(w, &nodes, block, out);
                }
                process_way(&holding, w, &nodes, &index, &relations, out, members);
            },
            |(_, members, block)| member_writer.append(&members).map(|()| block.finish()),
        )
    })
    .with_context(|| format!("reading ways from {}", path.display()))?;
    let blocks = blocks
        .into_iter()
        .collect::<std::io::Result<Vec<_>>>()
        .context("writing member ways")?;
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
                process_relation(&holding, rel, &members, &nodes, out, ext);
                progress.add(1);
            },
        );
    });
    info!(features = store.len() - before, elapsed = ?t.elapsed(), "pass 3: relations");

    if let Some(interiors) = interiors {
        let t = Instant::now();
        let index = interiors.index()?;
        let buildings = if index.is_empty() {
            Vec::new()
        } else {
            find_buildings(path, &index, &nodes, &areas, &members)
                .with_context(|| format!("reading buildings from {}", path.display()))?
        };
        info!(elapsed = ?t.elapsed(), "pass 4: buildings around interiors");
        index.release(&buildings, renderer, store)?;
    }

    let bounds = nodes.bounds();
    if let Some(ext) = streets {
        // The street stage needs neither: free their memory and page cache first.
        drop((areas, index));
        drop((members, nodes, relations));
        ext.finish(blocks, store, &connectivity)?;
    }
    Ok(bounds)
}

/// Pass 4: the buildings with an indoor element inside. Nearly all buildings are skipped after
/// looking up one of their nodes.
fn find_buildings(
    path: &Path,
    index: &Index,
    nodes: &NodeStore,
    areas: &[&OsmRelation],
    members: &MemberWays,
) -> Result<Vec<Building>> {
    let is_near = |id: Option<i64>| {
        id.and_then(|id| nodes.get(id))
            .is_some_and(|p| index.is_near(p))
    };
    let progress = Progress::default();
    let ways = report(
        "pass 4: buildings around interiors",
        Unit::Bytes,
        &progress,
        || {
            read_ways(
                path,
                &progress,
                Vec::new,
                |way, found| {
                    let OsmGeometry::Way { refs } = way.geometry else {
                        return;
                    };
                    let closed = refs.len() >= 4 && refs.first() == refs.last();
                    let geometry = WayGeometry {
                        refs,
                        store: nodes,
                        closed,
                        points: OnceCell::new(),
                    };
                    let source = SourceFeature {
                        geometry: &geometry,
                        ..SourceFeature::new(ElementKind::Way, way.id, way.tags, closed)
                    };
                    if is_building(&source)
                        && is_near(refs.first().copied())
                        && let Some(polygons) = geometry.polygons()
                    {
                        found.extend(index.building(&source, &polygons));
                    }
                },
                |found| found,
            )
        },
    )?;
    let relations = areas.par_iter().filter_map(|rel| {
        let tags: Vec<(&str, &str)> = rel.tags.iter().map(|(k, v)| (&**k, &**v)).collect();
        let geometry = RelationGeometry {
            rel,
            members,
            nodes,
            polygons: OnceCell::new(),
        };
        let source = SourceFeature {
            geometry: &geometry,
            ..SourceFeature::new(ElementKind::Relation, rel.id, &tags, true)
        };
        let mut ways = rel.members.iter().filter(|m| m.kind == MemberKind::Way);
        // Extracts lack some of the members.
        let mut near = || is_near(ways.find_map(|m| members.get(m.id)?.next()));
        (is_building(&source) && near())
            .then(|| index.building(&source, geometry.polygons()))
            .flatten()
    });
    let relations: Vec<Building> = relations.collect();
    Ok(ways.into_iter().flatten().chain(relations).collect())
}

fn keep_relation(profile: &impl Profile, streets: bool) -> impl Fn(&[(&str, &str)]) -> bool {
    move |tags| profile.keep_relation(tags) || (streets && tags.contains(&("type", "connectivity")))
}

/// Keep street movements out of the profile and the multipolygon member index.
fn take_connectivity(relations: &mut Vec<OsmRelation>) -> rustile_streets::Connectivity {
    let mut connectivity = rustile_streets::Connectivity::default();
    let mut kept = 0;
    relations.retain(|rel| {
        if rel.tag("type") != Some("connectivity") {
            return true;
        }
        if let Some((via, from, to, text)) = movement(rel)
            && connectivity.insert(via, from, to, text)
        {
            kept += 1;
        }
        false
    });
    info!(kept, "streets: connectivity relations");
    connectivity
}

/// A via way can span several junctions and cannot be assigned to one node.
fn movement(rel: &OsmRelation) -> Option<(i64, i64, i64, &str)> {
    if rel.members.len() != 3 {
        return None;
    }
    let member = |role: &str, kind| {
        rel.members
            .iter()
            .find(|m| &*m.role == role && m.kind == kind)
            .map(|m| m.id)
    };
    Some((
        member("via", MemberKind::Node)?,
        member("from", MemberKind::Way)?,
        member("to", MemberKind::Way)?,
        rel.tag("connectivity")?,
    ))
}

fn is_area_relation(rel: &OsmRelation) -> bool {
    matches!(rel.tag("type"), Some("multipolygon" | "boundary"))
}

/// Way id → `(relation index, member index)` of the kept relations it belongs to.
///
/// One flat array sorted by way id (16 bytes per membership, no allocation per way): on the
/// planet this indexes tens of millions of member ways.
struct MemberIndex {
    entries: Vec<(i64, u32, u32)>,
}

impl MemberIndex {
    fn new(relations: &[OsmRelation]) -> Self {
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

fn process_node<P: Profile>(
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

fn process_way<P: Profile>(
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

fn process_relation<P: Profile>(
    renderer: &Renderer<'_, P>,
    rel: &OsmRelation,
    members: &MemberWays,
    nodes: &NodeStore,
    out: &mut Writer<'_>,
    streets: Option<&Extension>,
) {
    let tags: Vec<(&str, &str)> = rel.tags.iter().map(|(k, v)| (&**k, &**v)).collect();
    let geometry = RelationGeometry {
        rel,
        members,
        nodes,
        polygons: OnceCell::new(),
    };
    if let Some(ext) = streets {
        ext.area(rel.id, &tags, || geometry.polygons().clone(), out);
    }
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
            GeomKind::Point if !self.closed => line_middle(self.points()).map(WorldGeom::Point),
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

#[test]
fn only_streets_keep_via_node_movements_separate_from_area_members() {
    use rustile_osm::Member;
    let profile = rustile_shortbread::Shortbread::default();
    let tags = [("type", "connectivity"), ("connectivity", "1:2")];
    assert!(!keep_relation(&profile, false)(&tags));
    assert!(keep_relation(&profile, true)(&tags));
    let mut rel = OsmRelation {
        id: 1,
        tags: tags.map(|(k, v)| (k.into(), v.into())).to_vec(),
        members: [
            ("to", MemberKind::Way, 33),
            ("via", MemberKind::Node, 22),
            ("from", MemberKind::Way, 11),
        ]
        .map(|(role, kind, id)| Member {
            kind,
            id,
            role: role.into(),
        })
        .to_vec(),
    };
    assert_eq!(movement(&rel), Some((22, 11, 33, "1:2")));
    let mut relations = vec![rel.clone()];
    rel.members[1].kind = MemberKind::Way;
    assert_eq!(movement(&rel), None);
    relations.push(rel.clone());
    rel.tags = vec![("type".into(), "multipolygon".into())];
    relations.push(rel);
    take_connectivity(&mut relations);
    assert_eq!(relations.len(), 1);
    assert!(is_area_relation(&relations[0]));
}
