//! Optional z15 geometry derived from the same OSM passes as Shortbread.
//! Direct features use OSM keys. Each tile owns its derived network features,
//! ordered by sorted way id and node id regardless of PBF worker scheduling.

use crate::pipeline::{BUFFER, Coverage};
use rayon::prelude::*;
use rustile_core::{
    ColId, ColumnDef, ColumnType, EXTENT, LayerId, LayerSchema, RenderedFeature, TileCoord, Value,
    WorldPoint, lon_lat_to_world,
};
use rustile_geom::{Polygon, RenderOptions, Ring, WORLD_METERS, WorldGeom, render};
use rustile_osm::{NodeStore, OsmElement, OsmGeometry};
use rustile_sort::{FeatureStore, Writer, pack_key};
use rustile_streets::{
    CrossSection, Crossing, MarkingKind, PartKind, RoadSegment, Signal, Structure, StructureKind,
    render_network_with_crossings,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    f64::consts::PI,
    sync::Arc,
};
use tracing::info;

pub(crate) const ZOOM: u8 = 15;
/// Twice the usual grid: about 0.1 m per unit at z15. `MapLibre` keeps every tile at 8192
/// units internally, so a finer grid would not show.
const STREET_EXTENT: u32 = 2 * EXTENT;
const SCALE: f64 = STREET_EXTENT as f64 / EXTENT as f64;
const COLUMNS: &[ColumnDef] = &[
    ColumnDef::new("kind", ColumnType::Str),
    ColumnDef::new("layer", ColumnType::I32),
    ColumnDef::new("structure", ColumnType::Str),
    ColumnDef::new("structure_type", ColumnType::Str),
    ColumnDef::new("surface", ColumnType::Str),
    ColumnDef::new("turn", ColumnType::Str),
    ColumnDef::new("bearing", ColumnType::F64),
];

#[derive(Clone, Copy)]
enum Layer {
    Walking,
    Deck,
    Surface,
    Junction,
    Part,
    Marking,
    Edge,
    Arrow,
    Signal,
}

pub(crate) fn layers() -> [LayerSchema; 9] {
    [
        "pedestrian_areas",
        "bridge_areas",
        "street_surfaces",
        "intersections",
        "street_parts",
        "lane_markings",
        "structure_edges",
        "lane_arrows",
        "signals",
    ]
    .map(|name| LayerSchema {
        min_zoom: ZOOM,
        extent: STREET_EXTENT,
        name,
        columns: if name == "lane_arrows" {
            COLUMNS
        } else {
            &COLUMNS[..5]
        },
    })
}

pub(crate) struct Extension {
    pub(crate) first_layer: u8,
    pub(crate) coverage: Option<Coverage>,
}

struct Tiles<'a, 'b> {
    out: &'a mut Writer<'b>,
    first: u8,
    owner: Option<TileCoord>,
    key: u64,
}

impl Tiles<'_, '_> {
    fn add(&mut self, layer: Layer, structure: &Structure, kind: &str, geometry: &WorldGeom) {
        let mut attrs = vec![
            (ColId(0), Value::from(kind)),
            (ColId(1), Value::from(i32::from(structure.layer))),
        ];
        if let Some(tag) = structure.kind.tag() {
            attrs.push((ColId(2), tag.into()));
        }
        if let Some(subtype) = structure.subtype.as_deref() {
            attrs.push((ColId(3), subtype.into()));
        }
        // Only areas carry a surface; markings, edges and points are paint or objects.
        if let (
            Layer::Walking | Layer::Deck | Layer::Surface | Layer::Junction | Layer::Part,
            Some(surface),
        ) = (layer, structure.surface.as_deref())
        {
            attrs.push((ColId(4), surface.into()));
        }
        self.emit(layer, structure.layer, attrs, geometry);
    }

    fn emit(&mut self, layer: Layer, level: i8, attrs: Vec<(ColId, Value)>, geometry: &WorldGeom) {
        let opts = RenderOptions {
            extent: STREET_EXTENT,
            buffer: BUFFER * SCALE,
            // Adjacent street polygons share edges exactly (a junction's sidewalk is its
            // outline minus its carriageway). Simplifying each one on its own moves the
            // two sides of a shared edge apart, leaving slivers at high zooms.
            tolerance: 0.,
            min_size: 0.,
        };
        let attrs = Arc::from(attrs);
        render(geometry, ZOOM, &opts, |tile, geom| {
            if self.owner.is_some_and(|owner| owner != tile) {
                return;
            }
            let layer = LayerId(self.first + layer as u8);
            self.out.add(
                pack_key(tile.tile_id(), layer.0, i32::from(level)),
                self.key,
                &RenderedFeature {
                    tile,
                    geom,
                    layer,
                    attrs: Arc::clone(&attrs),
                },
            );
        });
        self.key += 1;
    }

    fn markings(&mut self, s: &Structure, lines: Vec<(MarkingKind, Ring)>) {
        for (kind, line) in lines {
            let tag = match kind {
                MarkingKind::Stop => "stop",
                MarkingKind::Bus => "bus",
                MarkingKind::Cycle => "cycle",
                MarkingKind::ParkingSpace => "parking_space",
                MarkingKind::Parking => "parking",
                MarkingKind::Center => "center",
                MarkingKind::Edge => "edge",
                MarkingKind::Lane => "lane",
            };
            self.add(Layer::Marking, s, tag, &WorldGeom::Line(line));
        }
    }

    fn network(&mut self, segments: &[RoadSegment<'_>], crossings: &[Crossing]) {
        let network = render_network_with_crossings(segments, crossings);
        for c in network.crossings {
            for line in c.lines {
                self.add(
                    Layer::Marking,
                    &c.structure,
                    "crossing",
                    &WorldGeom::Line(line),
                );
            }
        }
        for j in network.junctions.into_values() {
            let s = &j.structure;
            self.markings(s, j.markings);
            for (k, p) in j.strips {
                self.add(Layer::Part, s, part(k), &WorldGeom::Polygons(p));
            }
            self.add(
                Layer::Junction,
                s,
                "sidewalk",
                &WorldGeom::Polygons(j.sidewalk),
            );
            self.add(
                Layer::Junction,
                s,
                "carriageway",
                &WorldGeom::Polygons(j.carriageway),
            );
        }
        for (segment, street) in segments.iter().zip(network.roads) {
            let Some(street) = street else {
                continue;
            };
            let s = &segment.section.structure;
            if let [strip] = segment.section.parts.as_slice()
                && strip.kind.is_pedestrian()
            {
                self.add(
                    Layer::Walking,
                    s,
                    part(strip.kind),
                    &WorldGeom::Polygons(street.surface),
                );
                continue;
            }
            self.add(
                Layer::Surface,
                s,
                "road",
                &WorldGeom::Polygons(street.surface),
            );
            if matches!(s.kind, StructureKind::Bridge | StructureKind::Tunnel) {
                for edge in street.edges {
                    self.add(Layer::Edge, s, "edge", &WorldGeom::Line(edge));
                }
            }
            for (strip, p) in segment.section.parts.iter().zip(street.parts) {
                self.add(Layer::Part, s, part(strip.kind), &WorldGeom::Polygons(p));
            }
            self.markings(s, street.markings);
            for a in street.arrows {
                let mut attrs = vec![
                    (ColId(1), i32::from(s.layer).into()),
                    (ColId(5), a.turn.as_str().into()),
                    (ColId(6), a.bearing.into()),
                ];
                if let Some(tag) = s.kind.tag() {
                    attrs.push((ColId(2), tag.into()));
                }
                self.emit(Layer::Arrow, s.layer, attrs, &WorldGeom::Point(a.point));
            }
        }
    }
}

fn part(kind: PartKind) -> &'static str {
    match kind {
        PartKind::Driving(_) => "driving",
        PartKind::Footway => "footway",
        PartKind::Steps => "steps",
        PartKind::Pedestrian => "pedestrian",
        PartKind::Path => "path",
        PartKind::Sidewalk => "sidewalk",
        PartKind::Parking(_) => "parking",
        PartKind::CycleLane(_) => "cycle_lane",
        PartKind::CycleTrack(_) => "cycle_track",
        PartKind::Bus(_) => "bus",
        PartKind::Shoulder => "shoulder",
        PartKind::Turn => "turn",
    }
}

/// A parking lot at street level: `amenity=parking` without a building, roof deck or
/// underground garage, which belong to other layers or are not visible from above.
fn parking_lot(tags: &[(&str, &str)]) -> bool {
    let get = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|p| p.1);
    get("amenity") == Some("parking")
        && get("building").is_none_or(|v| v == "no")
        && !matches!(
            get("parking"),
            Some("underground" | "multi-storey" | "rooftop" | "garage_boxes" | "carports")
        )
        && !matches!(get("location"), Some("underground" | "rooftop"))
        && get("indoor").is_none_or(|v| v == "no")
}

#[derive(Default)]
pub(crate) struct Block {
    ways: Vec<Way>,
    crossing_ways: Vec<CrossingWay>,
}

/// Nodes kept from pass 1: traffic controls and painted crossings.
#[derive(Default)]
pub(crate) struct NodeBlock {
    signals: Vec<(i64, Signal)>,
    crossings: Vec<(i64, WorldPoint)>,
}

/// A mapped `footway=crossing` way. Crossings are painted from their nodes on the road;
/// the way only gives the direction the stripes run across it.
struct CrossingWay {
    refs: Vec<i64>,
    line: Ring,
}

struct Way {
    id: i64,
    refs: Vec<i64>,
    line: Ring,
    section: CrossSection,
    path: bool,
}

impl Extension {
    fn direct<'a, 'b>(&self, out: &'a mut Writer<'b>, key: u64) -> Tiles<'a, 'b> {
        Tiles {
            out,
            first: self.first_layer,
            owner: None,
            key,
        }
    }

    pub(crate) fn node(&self, n: &OsmElement<'_>, nodes: &mut NodeBlock, out: &mut Writer<'_>) {
        let OsmGeometry::Node { lon, lat } = n.geometry else {
            return;
        };
        if Crossing::marked_node(n.tags) {
            nodes.crossings.push((n.id, lon_lat_to_world(lon, lat)));
        }
        if let Some(signal) = Signal::read(lon_lat_to_world(lon, lat), n.tags) {
            self.direct(out, n.id as u64).add(
                Layer::Signal,
                &signal.structure,
                "traffic_signals",
                &WorldGeom::Point(signal.point),
            );
            nodes.signals.push((n.id, signal));
        }
    }

    pub(crate) fn area(
        &self,
        id: i64,
        tags: &[(&str, &str)],
        polygons: impl FnOnce() -> Vec<Polygon>,
        out: &mut Writer<'_>,
    ) -> bool {
        let mut structure = Structure::read(tags);
        let (layer, kind) = if tags.contains(&("man_made", "bridge")) {
            structure.kind = StructureKind::Bridge;
            (Layer::Deck, "deck")
        } else if let Some(kind) = PartKind::pedestrian_area(tags) {
            (Layer::Walking, part(kind))
        } else if parking_lot(tags) {
            (Layer::Surface, "parking")
        } else {
            return false;
        };
        let relation =
            tags.contains(&("type", "multipolygon")) || tags.contains(&("type", "boundary"));
        self.direct(out, (id as u64) << 1 | u64::from(relation))
            .add(layer, &structure, kind, &WorldGeom::Polygons(polygons()));
        true
    }

    pub(crate) fn way(
        &self,
        w: &OsmElement<'_>,
        nodes: &NodeStore,
        block: &mut Block,
        out: &mut Writer<'_>,
    ) {
        let OsmGeometry::Way { refs } = w.geometry else {
            return;
        };
        if refs.len() < 2 || w.tags.is_empty() {
            return;
        }
        let points = || {
            refs.iter()
                .map(|id| nodes.get(*id))
                .collect::<Option<Ring>>()
        };
        if refs.len() >= 4
            && refs.first() == refs.last()
            && self.area(
                w.id,
                w.tags,
                || points().map_or_else(Vec::new, |ring| vec![vec![ring]]),
                out,
            )
        {
            return;
        }
        if w.tags.contains(&("footway", "crossing")) {
            if let Some(line) = points() {
                block.crossing_ways.push(CrossingWay {
                    refs: refs.to_vec(),
                    line,
                });
            }
            return;
        }
        let Some(section) = CrossSection::read(w.tags) else {
            return;
        };
        let Some(line) = points() else { return };
        let path = section.parts.len() == 1
            && (section.parts[0].kind.is_pedestrian()
                || matches!(section.parts[0].kind, PartKind::CycleTrack(_)));
        block.ways.push(Way {
            id: w.id,
            refs: refs.to_vec(),
            line,
            section,
            path,
        });
    }
}

#[derive(Default)]
struct Neighborhood {
    roads: Vec<usize>,
    signals: Vec<Signal>,
    crossings: Vec<Crossing>,
}

/// Include adjacent roads beyond the four-pixel output buffer so offsets,
/// crosswalks and sidewalk cuts use the same context on either side of a tile.
fn neighbors(line: &[WorldPoint], mut visit: impl FnMut(TileCoord)) {
    const N: u32 = 1 << ZOOM;
    const MARGIN: f64 = 0.125;
    let mut lo = [N; 2];
    let mut hi = [0; 2];
    for p in line {
        for i in 0..2 {
            let v = p[i] * f64::from(N);
            lo[i] = lo[i].min(((v - MARGIN) as u32).min(N - 1));
            hi[i] = hi[i].max(((v + MARGIN) as u32).min(N - 1));
        }
    }
    for x in lo[0]..=hi[0] {
        for y in lo[1]..=hi[1] {
            visit(TileCoord::new(ZOOM, x, y));
        }
    }
}

/// Mapped nodes on a straight street scatter by decimetres, and every lane, curb and
/// marking is offset from them, so the noise shows as wobbly edges at high zooms. Drop
/// interior nodes within this distance of the line between their neighbours.
const STRAIGHTEN_M: f64 = 0.25;

/// Douglas–Peucker on each stretch between nodes that must stay: way ends, nodes shared
/// with another road (junctions) and nodes carrying signals or crossings.
fn straighten(ways: &mut [Way], anchors: &BTreeSet<i64>) {
    let mut ids = ways
        .iter()
        .filter(|w| !w.path)
        .flat_map(|w| w.refs.iter().copied())
        .collect::<Vec<_>>();
    ids.par_sort_unstable();
    let shared = |id: i64| {
        let start = ids.partition_point(|&n| n < id);
        ids.get(start + 1) == Some(&id)
    };
    ways.par_iter_mut().for_each(|w| {
        let n = w.refs.len();
        if n < 3 {
            return;
        }
        let mut keep = (0..n)
            .map(|i| {
                i == 0
                    || i == n - 1
                    || (!w.path && shared(w.refs[i]))
                    || anchors.contains(&w.refs[i])
            })
            .collect::<Vec<_>>();
        // World units per metre at this latitude (Web Mercator scale factor).
        let scale = WORLD_METERS / ((1.0 - 2.0 * w.line[0][1]) * PI).cosh();
        let tolerance = STRAIGHTEN_M / scale;
        let fixed = (0..n).filter(|&i| keep[i]).collect::<Vec<_>>();
        for pair in fixed.windows(2) {
            douglas_peucker(&w.line, pair[0], pair[1], tolerance, &mut keep);
        }
        if keep.iter().all(|&k| k) {
            return;
        }
        let mut i = 0;
        w.refs.retain(|_| (keep[i], i += 1).0);
        let mut i = 0;
        w.line.retain(|_| (keep[i], i += 1).0);
    });
}

fn douglas_peucker(
    line: &[WorldPoint],
    first: usize,
    last: usize,
    tolerance: f64,
    keep: &mut [bool],
) {
    let [ax, ay] = line[first];
    let [bx, by] = line[last];
    let (dx, dy) = (bx - ax, by - ay);
    let len = dx.hypot(dy);
    let mut far = (0., first);
    for (i, &[px, py]) in line.iter().enumerate().take(last).skip(first + 1) {
        let d = if len == 0. {
            (px - ax).hypot(py - ay)
        } else {
            ((px - ax) * dy - (py - ay) * dx).abs() / len
        };
        if d > far.0 {
            far = (d, i);
        }
    }
    if far.0 > tolerance {
        keep[far.1] = true;
        douglas_peucker(line, first, far.1, tolerance, keep);
        douglas_peucker(line, far.1, last, tolerance, keep);
    }
}

/// Stripes run along the crossing way through the node when one is mapped, otherwise
/// straight across the road. The line reaches past the whole cross-section and is cut to
/// the carriageway when the tile is derived.
fn node_crossings(
    ways: &[Way],
    crossing_ways: &[CrossingWay],
    nodes: &[(i64, WorldPoint)],
) -> Vec<Crossing> {
    let wanted = nodes.iter().map(|n| n.0).collect::<BTreeSet<_>>();
    let mut on_road = BTreeMap::new();
    for (w, way) in ways.iter().enumerate() {
        if way.path || !way.section.parts.iter().any(|p| p.kind.travel()) {
            continue;
        }
        for (i, id) in way.refs.iter().enumerate() {
            if wanted.contains(id) {
                on_road.entry(*id).or_insert((w, i));
            }
        }
    }
    let mut across = BTreeMap::new();
    for c in crossing_ways {
        for (i, id) in c.refs.iter().enumerate() {
            if wanted.contains(id) {
                across.entry(*id).or_insert_with(|| tangent(&c.line, i));
            }
        }
    }
    nodes
        .iter()
        .filter_map(|&(id, point)| {
            let &(w, i) = on_road.get(&id)?;
            let road = &ways[w];
            let direction = across.get(&id).copied().flatten().or_else(|| {
                let [x, y] = tangent(&road.line, i)?;
                Some([-y, x])
            })?;
            let width = road.section.parts.iter().map(|p| p.width).sum::<f64>();
            let scale = WORLD_METERS / ((1.0 - 2.0 * point[1]) * PI).cosh();
            let reach = (width + 3.) / scale;
            let [dx, dy] = direction;
            Some(Crossing {
                way_id: id,
                structure: road.section.structure.clone(),
                line: vec![
                    [point[0] - reach * dx, point[1] - reach * dy],
                    [point[0] + reach * dx, point[1] + reach * dy],
                ],
                at: Some(road.line[i]),
            })
        })
        .collect()
}

/// Unit direction of a line at one of its points, from its neighbours.
fn tangent(line: &[WorldPoint], i: usize) -> Option<[f64; 2]> {
    let a = line[i.saturating_sub(1)];
    let b = line[(i + 1).min(line.len() - 1)];
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx.hypot(dy);
    (len > 0.).then(|| [dx / len, dy / len])
}

fn split(ways: &[Way]) -> Vec<RoadSegment<'_>> {
    let mut ids = ways
        .iter()
        .filter(|w| !w.path)
        .flat_map(|w| w.refs.iter().copied())
        .collect::<Vec<_>>();
    ids.par_sort_unstable();
    let shared = |id: i64| {
        let start = ids.partition_point(|&n| n < id);
        ids.get(start + 1) == Some(&id)
    };
    let mut segments = Vec::new();
    for w in ways {
        let mut start = 0;
        for end in 1..w.refs.len() {
            if end + 1 != w.refs.len() && (w.path || !shared(w.refs[end])) {
                continue;
            }
            // Paths keep their own endpoints and never create motor junctions.
            let n = segments.len() as i64;
            let nodes = if w.path {
                [-2 * n - 1, -2 * n - 2]
            } else {
                [w.refs[start], w.refs[end]]
            };
            segments.push(RoadSegment {
                nodes,
                line: &w.line[start..=end],
                section: &w.section,
                signals: &[],
                crossings: &[],
            });
            start = end;
        }
    }
    segments
}

impl Extension {
    pub(crate) fn finish(&self, blocks: Vec<Block>, nodes: Vec<NodeBlock>, store: &FeatureStore) {
        let mut ways = Vec::new();
        let mut crossing_ways = Vec::new();
        for block in blocks {
            ways.extend(block.ways);
            crossing_ways.extend(block.crossing_ways);
        }
        let (mut signals, mut crossing_nodes) = (Vec::new(), Vec::new());
        for block in nodes {
            signals.extend(block.signals);
            crossing_nodes.extend(block.crossings);
        }
        ways.par_sort_unstable_by_key(|w| w.id);
        signals.sort_by_key(|s| s.0);
        crossing_nodes.sort_unstable_by_key(|c| c.0);
        let anchors = signals
            .iter()
            .map(|s| s.0)
            .chain(crossing_nodes.iter().map(|c| c.0))
            .collect::<BTreeSet<_>>();
        straighten(&mut ways, &anchors);
        let crossings = node_crossings(&ways, &crossing_ways, &crossing_nodes);
        let roads = split(&ways);
        let mut jobs = BTreeMap::<TileCoord, Neighborhood>::new();
        let mut ends = Vec::new();
        for (i, road) in roads.iter().enumerate() {
            neighbors(road.line, |tile| {
                if self.coverage.as_ref().is_none_or(|c| c.contains(tile)) {
                    jobs.entry(tile).or_default().roads.push(i);
                }
            });
            for node in road.nodes {
                if node >= 0 {
                    ends.push((node, i));
                }
            }
        }
        ends.par_sort_unstable();
        for (_, signal) in signals {
            neighbors(&[signal.point], |tile| {
                if let Some(job) = jobs.get_mut(&tile) {
                    job.signals.push(signal.clone());
                }
            });
        }
        for crossing in crossings {
            neighbors(&crossing.line, |tile| {
                if let Some(job) = jobs.get_mut(&tile) {
                    job.crossings.push(crossing.clone());
                }
            });
        }
        info!(
            tiles = jobs.len(),
            segments = roads.len(),
            "deriving detailed streets"
        );
        jobs.into_par_iter().for_each_init(
            || store.writer(),
            |out, (tile, mut job)| {
                // A long segment's far junction can be outside the neighborhood.
                // Include every arm there so trims never depend on the tile.
                let count = job.roads.len();
                for i in 0..count {
                    for node in roads[job.roads[i]].nodes {
                        if node < 0 {
                            continue;
                        }
                        let start = ends.partition_point(|&(n, _)| n < node);
                        job.roads.extend(
                            ends[start..]
                                .iter()
                                .take_while(|(n, _)| *n == node)
                                .map(|&(_, i)| i),
                        );
                    }
                }
                job.roads.sort_unstable();
                job.roads.dedup();
                let segments = job
                    .roads
                    .iter()
                    .map(|&i| RoadSegment {
                        signals: &job.signals,
                        ..roads[i]
                    })
                    .collect::<Vec<_>>();
                // Reserve the high bit for derived paths sharing a layer with OSM areas.
                Tiles {
                    out,
                    first: self.first_layer,
                    owner: Some(tile),
                    key: 1 << 63,
                }
                .network(&segments, &job.crossings);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_road_nodes_split_both_ways_but_footways_do_not() {
        let way = |id, refs: Vec<i64>, path| Way {
            id,
            line: refs.iter().map(|n| [*n as f64, 0.]).collect(),
            refs,
            section: CrossSection::read(&[(
                "highway",
                if path { "footway" } else { "residential" },
            )])
            .unwrap(),
            path,
        };
        let ways = [
            way(1, vec![1, 2, 3, 4], false),
            way(2, vec![5, 2, 6], false),
            way(3, vec![2, 3], true),
        ];
        let segments = split(&ways);
        assert_eq!(segments.len(), 5);
        assert_eq!(segments[0].nodes, [1, 2]);
        assert_eq!(segments[1].nodes, [2, 4]);
        assert_eq!(segments[1].line.len(), 3);
        assert_eq!(segments[2].nodes, [5, 2]);
        assert_eq!(segments[3].nodes, [2, 6]);
        assert!(segments[4].nodes.iter().all(|&id| id < 0));
    }

    #[test]
    fn only_street_level_parking_lots_are_surfaces() {
        assert!(parking_lot(&[("amenity", "parking")]));
        assert!(parking_lot(&[
            ("amenity", "parking"),
            ("parking", "surface")
        ]));
        assert!(parking_lot(&[("amenity", "parking"), ("building", "no")]));
        assert!(!parking_lot(&[
            ("amenity", "parking"),
            ("parking", "underground")
        ]));
        assert!(!parking_lot(&[
            ("amenity", "parking"),
            ("parking", "multi-storey")
        ]));
        assert!(!parking_lot(&[("amenity", "parking"), ("building", "yes")]));
        assert!(!parking_lot(&[("amenity", "parking_space")]));
    }

    #[test]
    fn straightening_drops_scatter_but_keeps_junctions_and_bends() {
        // About 0.1 m of scatter per metre-scale unit at the equator: 1 m = 1 / WORLD_METERS.
        let m = 1. / WORLD_METERS;
        let way = |id, refs: Vec<i64>, line: Ring| Way {
            id,
            refs,
            line,
            section: CrossSection::read(&[("highway", "residential")]).unwrap(),
            path: false,
        };
        let mut ways = vec![
            way(
                1,
                vec![1, 2, 3, 4, 5, 6],
                [
                    [0., 0.],
                    [10., 0.1],
                    [20., -0.1],
                    [30., 0.],
                    [40., 0.1],
                    [40., 20.],
                ]
                .map(|[x, y]| [0.5 + x * m, 0.5 + y * m])
                .to_vec(),
            ),
            way(
                2,
                vec![3, 7],
                vec![[0.5 + 20. * m, 0.5], [0.5 + 20. * m, 0.5 + 10. * m]],
            ),
        ];
        straighten(&mut ways, &BTreeSet::new());
        // Node 3 joins way 2 and node 5 is the bend; 2 and 4 are scatter.
        assert_eq!(ways[0].refs, [1, 3, 5, 6]);
        assert_eq!(ways[0].line.len(), 4);
        assert_eq!(ways[1].refs, [3, 7]);
    }

    #[test]
    fn crossing_nodes_follow_their_way_or_cross_the_road_square() {
        let m = 1. / WORLD_METERS;
        let at = |x: f64, y: f64| [0.5 + x * m, 0.5 + y * m];
        let road = Way {
            id: 1,
            refs: vec![1, 2, 3, 4],
            line: vec![at(0., 0.), at(10., 0.), at(20., 0.), at(30., 0.)],
            section: CrossSection::read(&[("highway", "residential")]).unwrap(),
            path: false,
        };
        // A diagonal crossing way through node 2; node 3 has none; node 9 is on no road.
        let across = CrossingWay {
            refs: vec![10, 2, 11],
            line: vec![at(5., -5.), at(10., 0.), at(15., 5.)],
        };
        let crossings = node_crossings(
            &[road],
            &[across],
            &[(2, at(10., 0.)), (3, at(20., 0.)), (9, at(50., 0.))],
        );
        assert_eq!(crossings.len(), 2);
        let direction = |c: &Crossing| {
            let [a, b] = [c.line[0], c.line[1]];
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            [dx / dx.hypot(dy), dy / dx.hypot(dy)]
        };
        let [dx, dy] = direction(&crossings[0]);
        assert!((dx - dy).abs() < 1e-9 && dx > 0., "diagonal: {dx} {dy}");
        let [dx, dy] = direction(&crossings[1]);
        assert!(
            dx.abs() < 1e-9 && (dy.abs() - 1.).abs() < 1e-9,
            "square: {dx} {dy}"
        );
        assert_eq!(crossings[1].at, Some(at(20., 0.)));
    }

    #[test]
    fn junction_on_a_tile_corner_reaches_each_neighbor_once() {
        let mut tiles = Vec::new();
        neighbors(&[[0.5, 0.5], [0.5, 0.5]], |tile| tiles.push(tile));
        assert_eq!(tiles.len(), 4);
        tiles.dedup();
        assert_eq!(tiles.len(), 4);
    }
}
