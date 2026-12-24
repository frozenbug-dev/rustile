//! Marked pedestrian crossings, clipped to the asphalt between curbs.
use crate::{
    Approaches, Frame, Junction, MarkingKind, RoadSegment, Side,
    junction::extents,
    markings::{distance, project, sample},
    network::Ends,
    trim,
};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{clip::FloatClip, simplify::SimplifyShape, single::SingleFloatOverlay},
    mesh::float::{outline::offset::OutlineOffset, style::OutlineStyle},
    string::clip::ClipRule,
};
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring, line_length};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct Crossing {
    pub way_id: i64,
    pub structure: crate::Structure,
    pub line: Ring,
    /// A crossing mapped as a node on the road: the line runs through it and only the
    /// clipped piece at the node is painted, never a neighbouring carriageway.
    pub at: Option<WorldPoint>,
    /// The line follows a mapped path over the road. Otherwise it is only a guess, and the
    /// stripes run square across the road at the node.
    pub mapped: bool,
}

#[derive(Debug)]
pub struct Stripes {
    pub way_id: i64,
    pub structure: crate::Structure,
    /// Clipped centrelines in world coordinates, used to set back stop bars.
    pub(crate) lines: Vec<Ring>,
    /// Unit direction of the road below, east and north. The bars lie along it.
    pub(crate) along: Option<[f64; 2]>,
    /// Individual painted bars clipped to the finished carriageway, in world coordinates.
    pub polygons: Vec<Polygon>,
}

impl Stripes {
    pub(super) fn paint(
        &mut self,
        segments: &[RoadSegment<'_>],
        roads: &[Option<crate::StreetShapes>],
        junctions: &BTreeMap<i64, Junction>,
    ) {
        const HALF_WIDTH: f64 = 1.5;
        for line in &self.lines {
            let frame = Frame::new(line[0]);
            let local = |r: &Ring| r.iter().map(|&p| frame.local(p)).collect::<Ring>();
            let path = local(line);
            let length = line_length(&path);
            if length < 0.5 {
                continue;
            }
            let bounds = Bounds::new(line, (HALF_WIDTH + 0.25) / frame.scale);
            let areas = crate::network::carriageway(
                segments,
                roads,
                junctions,
                self.structure.level(),
                false,
                &bounds,
            )
            .map(|p| p.iter().map(local).collect::<Polygon>())
            .collect::<Vec<_>>();
            // Union before insetting so lane seams do not cut across the paint.
            // Leave room for independent rounding of curb and paint on the z15 grid.
            let mask = areas
                .simplify_shape(FillRule::NonZero)
                .outline(&OutlineStyle::new(-0.16));
            if mask.is_empty() {
                continue;
            }
            // Centre half-metre bars at one-metre intervals along each crossing, measured
            // square to the road when the crossing is oblique.
            let sine = |d: [f64; 2]| {
                self.along
                    .map(|u| (d[0] * u[1] - d[1] * u[0]).abs())
                    .filter(|&s| s > 0.35)
            };
            let step = 1. / sine(sample(&path, length / 2.).1).unwrap_or(1.);
            let count = (length / step).round() as u32;
            let mut bars = Vec::new();
            for i in 0..count {
                let along =
                    f64::midpoint(length - f64::from(count) * step, step) + f64::from(i) * step;
                let (p, d) = sample(&path, along);
                let (sine, across) = match (sine(d), self.along) {
                    (Some(s), Some(u)) => (s, u),
                    _ => (1., [-d[1], d[0]]),
                };
                let corner = |offset: f64, side: f64| {
                    [0, 1].map(|k| p[k] + (offset * d[k] + side * across[k]) / sine)
                };
                bars.push(vec![
                    corner(-0.25, -HALF_WIDTH),
                    corner(0.25, -HALF_WIDTH),
                    corner(0.25, HALF_WIDTH),
                    corner(-0.25, HALF_WIDTH),
                ]);
            }
            for polygon in bars.overlay(&mask, OverlayRule::Intersect, FillRule::NonZero) {
                self.polygons
                    .push(polygon.iter().map(|r| frame.line(r)).collect());
            }
        }
    }

    /// Lane lines stop at the stripes on their road.
    pub(super) fn interrupt(
        &self,
        roads: &mut [Option<crate::StreetShapes>],
        junctions: &mut BTreeMap<i64, Junction>,
        segments: &[RoadSegment<'_>],
    ) {
        const HALF: f64 = 1.8;
        let level = self.structure.level();
        for line in self.lines.iter().filter(|l| l.len() >= 2) {
            let frame = Frame::new(line[0]);
            let path = line.iter().map(|&p| frame.local(p)).collect::<Ring>();
            if line_length(&path) < 0.5 {
                continue;
            }
            let bounds = Bounds::new(line, HALF / frame.scale);
            let band = Side::new(&path, HALF).band(&Side::new(&path, -HALF));
            let cut = |markings: &mut Vec<(MarkingKind, Ring)>| {
                let rule = ClipRule {
                    invert: true,
                    boundary_included: false,
                };
                *markings = std::mem::take(markings)
                    .into_iter()
                    .flat_map(|(kind, line)| {
                        let painted = matches!(
                            kind,
                            MarkingKind::Lane | MarkingKind::Center | MarkingKind::Bus
                        );
                        if !painted || !bounds.meets(&line) {
                            return vec![(kind, line)];
                        }
                        line.iter()
                            .map(|&p| frame.local(p))
                            .collect::<Ring>()
                            .clip_by(&band, FillRule::NonZero, rule)
                            .into_iter()
                            .map(|piece| (kind, frame.line(&piece)))
                            .collect()
                    })
                    .collect();
            };
            for (road, shapes) in segments.iter().zip(roads.iter_mut()) {
                if let Some(shapes) = shapes
                    && road.section.structure.level() == level
                    && !shapes.markings.is_empty()
                    && bounds.meets(road.line)
                {
                    cut(&mut shapes.markings);
                }
            }
            for j in junctions.values_mut() {
                if j.structure.level() == level && !j.markings.is_empty() {
                    cut(&mut j.markings);
                }
            }
        }
    }
}

impl Crossing {
    /// Only painted pedestrian crossings get stripes. Bicycle-only ways and
    /// unmarked footways should leave the road surface visible.
    pub fn read(way_id: i64, line: &[WorldPoint], tags: &[(&str, &str)]) -> Option<Self> {
        let get = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|p| p.1);
        if get("footway") != Some("crossing")
            || get("highway") == Some("cycleway")
            || matches!(get("crossing"), Some("unmarked" | "no" | "informal"))
            || get("crossing:markings") == Some("no")
        {
            return None;
        }
        let mut line = line.to_vec();
        line.dedup();
        (line.len() >= 2).then_some(Self {
            way_id,
            line,
            structure: crate::Structure::read(tags),
            at: None,
            mapped: true,
        })
    }

    /// A painted pedestrian crossing mapped as a node on the road: `highway=crossing`, or a
    /// signal node that also carries `crossing=*`. Unmarked, informal and foot-less
    /// crossings get no stripes.
    pub fn marked_node(tags: &[(&str, &str)]) -> bool {
        let get = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|p| p.1);
        let crossing = get("crossing");
        (get("highway") == Some("crossing")
            || (get("highway") == Some("traffic_signals") && crossing.is_some()))
            && !matches!(crossing, Some("unmarked" | "no" | "informal"))
            && !matches!(get("crossing:markings"), Some("no"))
            && get("foot") != Some("no")
    }

    pub(super) fn clip(
        &self,
        roads: &[RoadSegment<'_>],
        approaches: &[Approaches<'_>],
        junctions: &BTreeMap<i64, Junction>,
    ) -> Option<Stripes> {
        if self.line.len() < 2 {
            return None;
        }
        let frame = Frame::new(self.line[0]);
        let local = |line: &[WorldPoint]| line.iter().map(|&p| frame.local(p)).collect::<Ring>();
        let original = local(&self.line);
        let mut extended = original.clone();
        let last = original.len() - 1;
        let bounds = Bounds::new(&self.line, 0.);
        let mut areas = Vec::<Polygon>::new();
        for (road, ctx) in roads.iter().zip(approaches) {
            if self.structure.level() != road.section.structure.level()
                || !bounds.meets(road.line)
                || !road.section.parts.iter().any(|p| p.kind.travel())
            {
                continue;
            }
            let mut line = local(road.line);
            line.dedup();
            if !intersects(&original, &line) {
                continue;
            }
            let mut offset = road.section.line_offset;
            let mut left = f64::NEG_INFINITY;
            let mut right = f64::INFINITY;
            for part in &road.section.parts {
                if part.kind.carriageway() {
                    left = left.max(offset);
                    right = right.min(offset - part.width);
                }
                offset -= part.width;
            }
            // The junction owns the trimmed ends. Including the whole way here
            // would paint stripes past the rounded curb into pedestrian space.
            if let Some(cut) = trim(&line, ctx.trims[0], ctx.trims[1]) {
                areas.extend(Side::new(&cut, left).band(&Side::new(&cut, right)));
            }
            for (end, prev) in [(0, 1), (last, last - 1)] {
                if let Some(p) = far_curb(original[prev], original[end], &line, left.max(-right)) {
                    extended[end] = p;
                }
            }
        }
        for polygon in junctions
            .values()
            .filter(|j| j.structure.level() == self.structure.level())
            .flat_map(|j| &j.carriageway)
        {
            if bounds.meets(&polygon[0]) {
                // Flipping world y back to north restores the winding of the local bands.
                areas.push(polygon.iter().map(|r| local(r)).collect());
            }
        }
        if areas.is_empty() {
            return None;
        }
        let rule = ClipRule {
            invert: false,
            boundary_included: true,
        };
        let lines: Vec<_> = extended
            .clip_by(&areas, FillRule::NonZero, rule)
            .into_iter()
            .filter(|part| intersects(part, &original))
            .map(|part| frame.line(&part))
            .collect();
        (!lines.is_empty()).then_some(Stripes {
            way_id: self.way_id,
            structure: self.structure.clone(),
            lines,
            along: None,
            polygons: Vec::new(),
        })
    }

    /// Paint a crossing mapped as a node: across the one road it is on, clear of the main
    /// road next to it, and from curb to curb.
    pub(super) fn place(
        &self,
        at: WorldPoint,
        roads: &[RoadSegment<'_>],
        approaches: &[Approaches<'_>],
        junctions: &BTreeMap<i64, Junction>,
        ends: &Ends,
    ) -> Option<Stripes> {
        let frame = Frame::new(at);
        let (road, line, start) = self.road_below(&frame, at, roads)?;
        let length = line_length(&line);
        let [first, last] = [self.line[0], self.line[self.line.len() - 1]].map(|p| frame.local(p));
        let mapped = {
            let len = distance(first, last);
            let d = [(last[0] - first[0]) / len, (last[1] - first[1]) / len];
            let t = heading(&line, start);
            // Nobody walks a crossing along the road: such a path only touches the node.
            (self.mapped && (t[0] * d[1] - t[1] * d[0]).abs() > 25_f64.to_radians().sin())
                .then_some(d)
        };
        // Pointing to the left of the road, with the sine of the angle between them.
        let across = |s: f64| {
            let t = heading(&line, s);
            let d = mapped.unwrap_or([-t[1], t[0]]);
            let sine = t[0] * d[1] - t[1] * d[0];
            ([d[0] * sine.signum(), d[1] * sine.signum()], sine.abs(), t)
        };
        let section = roads[road].section;
        let curb = extents(section, true).1;
        let mut s = start;
        for end in [0, 1] {
            let (from, step) = if end == 0 {
                (s, 0.25)
            } else {
                (length - s, -0.25)
            };
            if from > NEAR_JUNCTION {
                continue;
            }
            let main = main_road(roads, ends, road, end, &frame);
            let clear = |s: f64| {
                let (d, sine, t) = across(s);
                let p = sample(&line, s).0;
                let (left, right) = (curb[0] / sine, curb[1] / sine);
                let count = ((left + right) / 0.5).ceil().max(1.) as u32;
                (0..=count).all(|i| {
                    let a = -right + (left + right) * f64::from(i) / f64::from(count);
                    [-1.9, 0., 1.9].into_iter().all(|b| {
                        let q = [0, 1].map(|k| p[k] + a * d[k] + b * t[k]);
                        main.iter().all(|(axis, curb)| !covers(axis, *curb, q))
                    })
                })
            };
            if !main.is_empty()
                && let Some(moved) = (0..=36)
                    .map(|i| (i, s + step * f64::from(i)))
                    .take_while(|(i, s)| *i == 0 || (0.5..length - 0.5).contains(s))
                    .find(|&(_, s)| clear(s))
                    .map(|(_, s)| s)
            {
                s = moved;
            }
        }
        let (d, sine, along) = across(s);
        let p = sample(&line, s).0;
        let point = |t: f64| [p[0] + t * d[0], p[1] + t * d[1]];
        let natural = [curb[0] / sine, curb[1] / sine];
        let reach = vec![point(-natural[1] - FLARE), point(natural[0] + FLARE)];
        let areas = self.asphalt(&frame, &reach, roads, approaches, junctions);
        let rule = ClipRule {
            invert: false,
            boundary_included: true,
        };
        let piece = reach
            .clip_by(&areas, FillRule::NonZero, rule)
            .into_iter()
            .find(|part| part.len() >= 2 && project(part, p).0 < 0.05)?;
        let mut range = [f64::INFINITY, f64::NEG_INFINITY];
        for q in &piece {
            let t = (q[0] - p[0]) * d[0] + (q[1] - p[1]) * d[1];
            range = [range[0].min(t), range[1].max(t)];
        }
        // Follow a rounded corner to its curb, but never run on into another street.
        let stop = |t: f64, natural: f64| {
            if t > natural + FLARE - 0.05 {
                natural
            } else {
                t
            }
        };
        let ends = [
            point(-stop(-range[0], natural[1])),
            point(stop(range[1], natural[0])),
        ];
        Some(Stripes {
            way_id: self.way_id,
            structure: self.structure.clone(),
            lines: vec![frame.line(&ends)],
            along: Some(along),
            polygons: Vec::new(),
        })
    }

    /// The segment this crossing's node is on, as `(index, local line, distance)`. Where
    /// roads meet at the node, the one the mapped path crosses most squarely.
    fn road_below(
        &self,
        frame: &Frame,
        at: WorldPoint,
        roads: &[RoadSegment<'_>],
    ) -> Option<(usize, Ring, f64)> {
        let bounds = Bounds::new(&[at], 0.1 / frame.scale);
        let [first, last] = [self.line[0], self.line[self.line.len() - 1]].map(|p| frame.local(p));
        let mut best: Option<(f64, (usize, Ring, f64))> = None;
        for (i, road) in roads.iter().enumerate() {
            if self.structure.level() != road.section.structure.level()
                || !bounds.meets(road.line)
                || !road.section.parts.iter().any(|p| p.kind.travel())
            {
                continue;
            }
            let mut line = road.line.iter().map(|&p| frame.local(p)).collect::<Ring>();
            line.dedup();
            let (off, s) = project(&line, [0., 0.]);
            if line.len() < 2 || off > 0.05 {
                continue;
            }
            let t = heading(&line, s);
            let d = [last[0] - first[0], last[1] - first[1]];
            let square = if self.mapped {
                (t[0] * d[1] - t[1] * d[0]).abs() / d[0].hypot(d[1])
            } else {
                1.
            };
            if best.as_ref().is_none_or(|b| square > b.0 + 0.01) {
                best = Some((square, (i, line, s)));
            }
        }
        best.map(|b| b.1)
    }

    /// Trimmed carriageways and junctions around a local line.
    fn asphalt(
        &self,
        frame: &Frame,
        line: &Ring,
        roads: &[RoadSegment<'_>],
        approaches: &[Approaches<'_>],
        junctions: &BTreeMap<i64, Junction>,
    ) -> Vec<Polygon> {
        let near = Bounds::new(&frame.line(line), 15. / frame.scale);
        let touching = Bounds::new(&frame.line(line), 0.);
        let mut areas = Vec::new();
        for (road, ctx) in roads.iter().zip(approaches) {
            if self.structure.level() != road.section.structure.level()
                || !near.meets(road.line)
                || !road.section.parts.iter().any(|p| p.kind.travel())
            {
                continue;
            }
            let mut axis = road.line.iter().map(|&p| frame.local(p)).collect::<Ring>();
            axis.dedup();
            let [left, right] = extents(road.section, true).1;
            if let Some(cut) = trim(&axis, ctx.trims[0], ctx.trims[1]) {
                areas.extend(Side::new(&cut, left).band(&Side::new(&cut, -right)));
            }
        }
        for polygon in junctions
            .values()
            .filter(|j| j.structure.level() == self.structure.level())
            .flat_map(|j| &j.carriageway)
        {
            if touching.meets(&polygon[0]) {
                areas.push(
                    polygon
                        .iter()
                        .map(|r| r.iter().map(|&p| frame.local(p)).collect())
                        .collect(),
                );
            }
        }
        // Grow the pieces a little, or a seam between two of them would end the crossing.
        areas
            .simplify_shape(FillRule::NonZero)
            .outline(&OutlineStyle::new(0.02))
    }
}

/// Crossings this close to a junction may stand in the main road's lanes, in metres: the
/// node is often mapped where the footway meets the side street's centre line.
const NEAR_JUNCTION: f64 = 15.;
/// How far a crossing follows a rounded corner past the road's own width, in metres.
const FLARE: f64 = 4.;

/// Direction of a road around a point, over four metres so that a node next to it does not
/// skew the crossing.
fn heading(line: &[WorldPoint], s: f64) -> [f64; 2] {
    let a = sample(line, (s - 2.).max(0.)).0;
    let b = sample(line, (s + 2.).min(line_length(line))).0;
    let len = distance(a, b);
    if len < 1e-6 {
        return sample(line, s).1;
    }
    [(b[0] - a[0]) / len, (b[1] - a[1]) / len]
}

/// Whether a point is on a carriageway with these curb distances, but not past its ends.
fn covers(axis: &[WorldPoint], curb: [f64; 2], q: [f64; 2]) -> bool {
    let (off, s) = project(axis, q);
    let (p, d) = sample(axis, s);
    let side = d[0] * (q[1] - p[1]) - d[1] * (q[0] - p[0]);
    let past = (d[0] * (q[0] - p[0]) + d[1] * (q[1] - p[1])).abs() > 0.05 * off.max(0.1)
        && (s < 0.01 || s > line_length(axis) - 0.01);
    !past && off < curb[usize::from(side < 0.)]
}

/// The arms of a road that passes the junction at `end` of a segment, if the segment only
/// joins it there: local lines with their curb distances.
fn main_road(
    roads: &[RoadSegment<'_>],
    ends: &Ends,
    road: usize,
    end: usize,
    frame: &Frame,
) -> Vec<(Ring, [f64; 2])> {
    let Some(arms) = ends.get(&roads[road].nodes[end]) else {
        return Vec::new();
    };
    let bend =
        |a: f64, b: f64| ((a - b).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI).abs();
    let straight = |a: f64, b: f64| bend(a, b) <= 35_f64.to_radians();
    let own = roads[road].bearing(end);
    let others = arms
        .iter()
        .filter(|&&(i, at)| {
            (i, at) != (road, end) && roads[i].section.parts.iter().any(|p| p.kind.travel())
        })
        .map(|&(i, at)| (i, roads[i].bearing(at)))
        .collect::<Vec<_>>();
    // The arm this road continues on, unless that arm has a straighter continuation.
    let others = others
        .iter()
        .copied()
        .filter(|a| {
            let best = others
                .iter()
                .filter(|b| b.0 != a.0)
                .map(|b| bend(a.1, b.1))
                .fold(f64::INFINITY, f64::min);
            !straight(own, a.1) || best < bend(own, a.1)
        })
        .collect::<Vec<_>>();
    others
        .iter()
        .filter(|a| others.iter().any(|b| straight(a.1, b.1)))
        .map(|&(i, _)| {
            let line = roads[i].line.iter().map(|&p| frame.local(p)).collect();
            (line, extents(roads[i].section, true).1)
        })
        .collect()
}

// Bounds in world coordinates. A margin lets nearby stripes affect stop lines.
pub(super) struct Bounds([f64; 4]);

impl Bounds {
    pub(super) fn new(line: &[WorldPoint], margin: f64) -> Self {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for &[x, y] in line {
            b[0] = b[0].min(x - margin);
            b[1] = b[1].min(y - margin);
            b[2] = b[2].max(x + margin);
            b[3] = b[3].max(y + margin);
        }
        Self(b)
    }
    pub(super) fn meets(&self, line: &[WorldPoint]) -> bool {
        let [x, y, r, b] = self.0;
        let [x2, y2, r2, b2] = Self::new(line, 0.).0;
        x <= r2 && x2 <= r && y <= b2 && y2 <= b
    }
}

pub(super) fn intersects(a: &[WorldPoint], b: &[WorldPoint]) -> bool {
    let side = |line: &[WorldPoint], p: WorldPoint| {
        (line[1][0] - line[0][0]) * (p[1] - line[0][1])
            - (line[1][1] - line[0][1]) * (p[0] - line[0][0])
    };
    // Overlay rounding may move coincident lines by a fraction of a millimetre.
    a.windows(2).any(|s| {
        b.windows(2).any(|t| {
            (side(s, t[0]) * side(s, t[1]) < 0. && side(t, s[0]) * side(t, s[1]) < 0.)
                || s.iter().any(|&p| project(t, p).0 < 1e-5)
                || t.iter().any(|&p| project(s, p).0 < 1e-5)
        })
    })
}

/// Extend a crossing mapped only to the road center, except at junction nodes.
/// Cap the reach at the equivalent of a 30 degree crossing.
fn far_curb(
    before: WorldPoint,
    end: WorldPoint,
    road: &[WorldPoint],
    extent: f64,
) -> Option<WorldPoint> {
    let (dist, along) = project(road, end);
    let len = distance(before, end);
    if dist > 0.5
        || len == 0.
        || distance(road[0], end) <= 1.
        || distance(road[road.len() - 1], end) <= 1.
    {
        return None;
    }
    let d = [(end[0] - before[0]) / len, (end[1] - before[1]) / len];
    let a = sample(road, along - 0.5).0;
    let b = sample(road, along + 0.5).0;
    let sine = ((b[0] - a[0]) * d[1] - (b[1] - a[1]) * d[0]).abs() / distance(a, b);
    let reach = (extent + 0.5) / sine.max(0.5);
    Some([end[0] + reach * d[0], end[1] + reach * d[1]])
}
