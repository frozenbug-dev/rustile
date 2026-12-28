//! Smooth joins between trimmed road ends, in metres around a shared node.
use crate::{
    CrossSection, Frame, MarkingKind, PartKind, RoadClass,
    markings::{beside, distance, project, sample},
    offset::{parallel, remove_spikes},
};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{clip::FloatClip, simplify::SimplifyShape, single::SingleFloatOverlay},
    mesh::float::{
        outline::offset::OutlineOffset,
        style::{LineJoin, OutlineStyle},
    },
    string::clip::ClipRule,
};
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring, line_length, polygons_area};
use std::f64::consts::{PI, TAU};

/// How far along an arm two curbs may meet, in metres. Keeps a junction within the street
/// tile's neighbourhood.
const REACH: f64 = 80.;
/// The longest cut a sharp side road takes from the road it joins, in metres. The side road
/// keeps the whole cut: its lanes start where the two are apart.
const SHARP_CUT: f64 = 8.;

/// A road touching the junction, with its original way orientation.
#[derive(Debug, Clone, Copy)]
pub struct Arm<'a> {
    pub line: &'a [WorldPoint],
    pub section: &'a CrossSection,
    pub at_start: bool,
    /// Where a short road goes on straight past its far end, so a corner next to it can
    /// round off as if the road were not split there.
    pub beyond: Option<Beyond<'a>>,
}

/// The road after an arm's far node; `at_start` when it starts there.
#[derive(Debug, Clone, Copy)]
pub struct Beyond<'a> {
    pub line: &'a [WorldPoint],
    pub section: &'a CrossSection,
    pub at_start: bool,
}

#[derive(Debug, Default)]
pub struct Junction {
    pub structure: crate::Structure,
    /// Metres to cut from each input arm, in input order.
    pub trims: Vec<f64>,
    /// Exposed bridge edges, excluding cuts shared with approach roads.
    pub edges: Vec<Ring>,
    pub carriageway: Vec<Polygon>,
    pub sidewalk: Vec<Polygon>,
    pub markings: Vec<(MarkingKind, Ring)>,
    pub strips: Vec<(PartKind, Vec<Polygon>)>,
    /// Some corner reaches past an arm's cut, over the arm's own sidewalk.
    pub overflows: bool,
}

struct End {
    index: usize,
    /// The road's centre line away from the node, and past its far end if known.
    axis: Ring,
    /// The road's own share of the axis, in metres.
    length: f64,
    angle: f64,
    trim: f64,
    limit: f64,
    // Left and right extents looking away from the node.
    outer: [f64; 2],
    curb: [f64; 2],
    /// The same extents past the far end.
    beyond: ([f64; 2], [f64; 2]),
    // Travel lanes arriving at and leaving this node, regardless of way orientation.
    traffic: [usize; 2],
    marked: bool,
    class: RoadClass,
    /// Left and right offsets of each travel lane, from left to right.
    lanes: Vec<[f64; 2]>,
    markings: Vec<(MarkingKind, f64)>,
    strips: Vec<(PartKind, f64, f64)>,
}

/// One of the parallel lines of a road.
#[derive(Debug, Clone, Copy)]
enum Edge {
    /// The left (0) or right (1) curb.
    Curb(usize),
    /// The left (0) or right (1) outside, including sidewalks.
    Outer(usize),
    /// A fixed offset to the left.
    At(f64),
}

/// Widths of a section looking away from the node: outer and curb extents.
pub(super) fn extents(section: &CrossSection, at_start: bool) -> ([f64; 2], [f64; 2]) {
    let width = section.parts.iter().map(|p| p.width).sum::<f64>();
    let mut left = section.line_offset;
    let outer = [left, width - left];
    let mut curb = [f64::NEG_INFINITY; 2];
    for part in &section.parts {
        if part.kind.carriageway() {
            curb[0] = curb[0].max(left);
            curb[1] = curb[1].max(part.width - left);
        }
        left -= part.width;
    }
    if !curb[0].is_finite() {
        curb = outer;
    }
    let turn = |mut v: [f64; 2]| {
        if !at_start {
            v.reverse();
        }
        v
    };
    (turn(outer), turn(curb))
}

/// The part of a line from `from` to `to` metres. A single point when they are equal.
pub(super) fn stretch(line: &[[f64; 2]], from: f64, to: f64) -> Ring {
    let mut result = vec![sample(line, from).0];
    let mut along = 0.;
    for pair in line.windows(2) {
        along += distance(pair[0], pair[1]);
        if along > from + 1e-6 && along < to - 1e-6 {
            result.push(pair[1]);
        }
    }
    result.push(sample(line, to).0);
    result.dedup_by(|a, b| distance(*a, *b) < 1e-6);
    result
}

impl End {
    fn new(index: usize, arm: Arm<'_>, frame: &Frame, angle: Option<f64>) -> Option<Self> {
        let mut line: Ring = arm.line.iter().map(|&p| frame.local(p)).collect();
        let mut parts = arm.section.parts.clone();
        let width = parts.iter().map(|p| p.width).sum::<f64>();
        let mut left = arm.section.line_offset;
        if !arm.at_start {
            line.reverse();
            parts.reverse();
            left = width - left;
        }
        line.dedup_by(|a, b| distance(*a, *b) < 1e-6);
        let length = line_length(&line);
        if length < 0.05
            || parts.is_empty()
            || (angle.is_none() && distance(line[0], [0., 0.]) > 0.01)
        {
            return None;
        }
        let p = sample(&line, 5_f64.min(length / 2.)).0;
        let (outer, curb) = extents(arm.section, arm.at_start);
        let mut markings = Vec::new();
        let mut strips = Vec::new();
        let mut lanes = Vec::new();
        let mut traffic = [0; 2];
        for (i, part) in parts.iter().enumerate() {
            if let Some(d) = part.kind.traffic().filter(|d| *d != crate::Direction::Both) {
                traffic[usize::from((d == crate::Direction::Forward) == arm.at_start)] += 1;
            }
            let right = left - part.width;
            if part.kind.travel() {
                lanes.push([left, right]);
            }
            if !part.kind.travel() || matches!(part.kind, PartKind::Bus(_)) {
                strips.push((part.kind, left, right));
            }
            if arm.section.marked
                && i > 0
                && let Some(kind) = MarkingKind::between(parts[i - 1].kind, part.kind)
            {
                markings.push((kind, left));
            }
            left = right;
        }
        let mut axis = line;
        let mut beyond = (outer, curb);
        if let Some(next) = arm.beyond.filter(|_| length < REACH) {
            beyond = extents(next.section, next.at_start);
            let points = next.line.iter().map(|&p| frame.local(p));
            if next.at_start {
                axis.extend(points);
            } else {
                axis.extend(points.rev());
            }
            axis.dedup_by(|a, b| distance(*a, *b) < 1e-6);
        }
        if line_length(&axis) > REACH.max(length) {
            axis = stretch(&axis, 0., REACH.max(length));
        }
        Some(Self {
            index,
            axis,
            length,
            angle: angle.unwrap_or_else(|| p[1].atan2(p[0])),
            trim: 0.,
            limit: length * 0.45,
            outer,
            curb,
            beyond,
            traffic,
            marked: arm.section.marked,
            class: arm.section.class,
            lanes,
            markings,
            strips,
        })
    }

    fn width(&self, outer: bool) -> [f64; 2] {
        if outer { self.outer } else { self.curb }
    }

    fn offset(&self, edge: Edge, beyond: bool) -> f64 {
        let side = |v: [f64; 2], i: usize| if i == 0 { v[0] } else { -v[1] };
        match edge {
            Edge::Curb(i) if beyond => side(self.beyond.1, i),
            Edge::Outer(i) if beyond => side(self.beyond.0, i),
            Edge::Curb(i) => side(self.curb, i),
            Edge::Outer(i) => side(self.outer, i),
            Edge::At(x) => x,
        }
    }

    /// Point and outward tangent on an edge.
    fn at(&self, edge: Edge, along: f64) -> ([f64; 2], [f64; 2]) {
        let (p, d) = sample(&self.axis, along);
        (beside(p, d, self.offset(edge, along > self.length)), d)
    }

    fn endpoint(&self, offset: f64) -> ([f64; 2], [f64; 2]) {
        self.at(Edge::At(offset), self.trim)
    }

    /// An edge between two distances from the node, in that order.
    fn edge(&self, edge: Edge, from: f64, to: f64) -> Ring {
        let (low, high) = (from.min(to), from.max(to));
        let mut result = Ring::new();
        for (a, b, beyond) in [
            (low, high.min(self.length), false),
            (low.max(self.length), high, true),
        ] {
            if b - a < 1e-6 {
                continue;
            }
            let line = stretch(&self.axis, a, b);
            if line.len() >= 2 {
                result.extend(parallel(&line, self.offset(edge, beyond)));
            }
        }
        if result.is_empty() {
            result.push(self.at(edge, low).0);
        }
        if from > to {
            result.reverse();
        }
        result
    }

    /// No sidewalks or anything else outside the curbs, here or past the far end.
    fn all_asphalt(&self) -> bool {
        let same = |a: [f64; 2], b: [f64; 2]| (0..2).all(|i| (a[i] - b[i]).abs() < 1e-9);
        same(self.outer, self.curb) && same(self.beyond.0, self.beyond.1)
    }

    /// Whether this road carries on past the node, rather than joining another one.
    fn passes(&self, ends: &[Self]) -> bool {
        ends.iter()
            .any(|b| b.index != self.index && opposite(self, b))
    }
}

fn opposite(a: &End, b: &End) -> bool {
    (gap(a, b) - PI).abs() <= 35_f64.to_radians()
}

/// A cubic between two points, leaving against `u` and arriving along `v`. The handles
/// are fractions of the distance.
pub(super) fn bezier(
    (p, u): ([f64; 2], [f64; 2]),
    (q, v): ([f64; 2], [f64; 2]),
    first: f64,
    last: f64,
) -> Ring {
    let length = distance(p, q);
    if length < 1e-6 {
        return vec![p];
    }
    let (first, last) = (first * length, last * length);
    (0..=12)
        .map(|i| {
            let t = f64::from(i) / 12.;
            let s = 1. - t;
            [0, 1].map(|j| {
                s * s * s * p[j]
                    + 3. * s * s * t * (p[j] - first * u[j])
                    + 3. * s * t * t * (q[j] - last * v[j])
                    + t * t * t * q[j]
            })
        })
        .collect()
}

/// An S-shaped cubic with its tangents aligned to the two trimmed roads.
fn curve(a: &End, left: f64, b: &End, right: f64) -> Ring {
    bezier(a.endpoint(left), b.endpoint(right), 0.45, 0.45)
}

/// The arc between two outward tangents: the handle length of a circle for their angle.
fn arc(from: ([f64; 2], [f64; 2]), to: ([f64; 2], [f64; 2])) -> Ring {
    let (u, v) = (from.1, to.1);
    let turn = PI - (u[0] * v[0] + u[1] * v[1]).clamp(-1., 1.).acos();
    let handle = if turn < 0.01 {
        1. / 3.
    } else {
        4. / 3. * (turn / 4.).tan() / (2. * (turn / 2.).sin())
    };
    bezier(from, to, handle, handle)
}

/// Follow both roads through the node and bend only where they meet. `x` and `y` are
/// offsets looking away from the node, so a straight line has `y == -x`.
fn follow(a: &End, x: Edge, b: &End, y: Edge) -> Ring {
    let bend = (gap(a, b) - PI).abs().min(1.2);
    let (l, r) = (a.offset(x, false), b.offset(y, false));
    let blend = (4. * (l + r).abs())
        .max(2. * l.abs().max(r.abs()) * (bend / 2.).tan() + 3.)
        .min(20.);
    let (s, t) = (blend.min(a.trim), blend.min(b.trim));
    let mut line = a.edge(x, a.trim, s);
    line.extend(bezier(a.at(x, s), b.at(y, t), 0.4, 0.4));
    line.extend(b.edge(y, t, b.trim));
    line.dedup_by(|p, q| distance(*p, *q) < 1e-6);
    line
}

/// Where the curbs of two neighbouring arms part, and how the corner between them is
/// rounded.
#[derive(Debug, Clone, Copy)]
struct Corner {
    /// Ends of the arc, in metres along each arm.
    arc: [f64; 2],
}

/// The corner between the left edge of `a` and the right edge of `b`, the next arm
/// counterclockwise. None where the two edges make a straight or outer bend.
fn corner(a: &End, b: &End, outer: bool) -> Option<Corner> {
    let angle = gap(a, b);
    if !(1e-6..160_f64.to_radians()).contains(&angle) {
        return None;
    }
    let (x, y) = if outer {
        (Edge::Outer(0), Edge::Outer(1))
    } else {
        (Edge::Curb(0), Edge::Curb(1))
    };
    // Most curbs meet close by; only sharp angles need the whole reach.
    let hit = [25., REACH].into_iter().find_map(|reach| {
        let first = a.edge(x, 0., reach.min(line_length(&a.axis)));
        let second = b.edge(y, 0., reach.min(line_length(&b.axis)));
        nearest_crossing(&first, &second)
    })?;
    let at = [project(&a.axis, hit).1, project(&b.axis, hit).1];
    let (u, v) = (sample(&a.axis, at[0]).1, sample(&b.axis, at[1]).1);
    let angle = (u[0] * v[0] + u[1] * v[1]).clamp(-1., 1.).acos();
    // A 5 m curb radius, less on driveways. The outside of a sidewalk shares its centre.
    let narrow = a.curb[0] + a.curb[1] < 5.6 || b.curb[0] + b.curb[1] < 5.6;
    let mut radius = if narrow { 3.5 } else { 5. };
    if outer {
        let walk = (a.outer[0] - a.curb[0]).min(b.outer[1] - b.curb[1]);
        radius = f64::max(radius - walk, 1.5);
    }
    let reach = (radius / (angle / 2.).tan()).min(10.);
    Some(Corner {
        arc: [
            (at[0] + reach).min(line_length(&a.axis)),
            (at[1] + reach).min(line_length(&b.axis)),
        ],
    })
}

/// Where two lines cross, closest to their starts.
fn nearest_crossing(first: &[[f64; 2]], second: &[[f64; 2]]) -> Option<[f64; 2]> {
    let mut best: Option<(f64, [f64; 2])> = None;
    let mut s = 0.;
    for p in first.windows(2) {
        let mut t = 0.;
        for q in second.windows(2) {
            if let Some((i, j)) = meet(p, q) {
                let hit = [0, 1].map(|k| p[0][k] + i * (p[1][k] - p[0][k]));
                let sum = s + i * distance(p[0], p[1]) + t + j * distance(q[0], q[1]);
                if best.is_none_or(|b| sum < b.0) {
                    best = Some((sum, hit));
                }
            }
            t += distance(q[0], q[1]);
        }
        s += distance(p[0], p[1]);
    }
    best.map(|b| b.1)
}

/// Shares of two segments where they cross.
pub(super) fn meet(p: &[[f64; 2]], q: &[[f64; 2]]) -> Option<(f64, f64)> {
    let u = [p[1][0] - p[0][0], p[1][1] - p[0][1]];
    let v = [q[1][0] - q[0][0], q[1][1] - q[0][1]];
    let det = u[0] * v[1] - u[1] * v[0];
    if det.abs() < 1e-12 {
        return None;
    }
    let d = [q[0][0] - p[0][0], q[0][1] - p[0][1]];
    let i = (d[0] * v[1] - d[1] * v[0]) / det;
    let j = (d[0] * u[1] - d[1] * u[0]) / det;
    ((0.0..=1.).contains(&i) && (0.0..=1.).contains(&j)).then_some((i, j))
}

/// The line round a corner at one distance from each axis, from cut to cut.
fn round(a: &End, x: Edge, b: &End, y: Edge, corner: Corner) -> Ring {
    let [s, t] = corner.arc;
    let mut line = a.edge(x, a.trim, s);
    line.extend(arc(a.at(x, s), b.at(y, t)));
    line.extend(b.edge(y, t, b.trim));
    line.dedup_by(|p, q| distance(*p, *q) < 1e-6);
    line
}

fn between(mut left: Ring, right: Ring) -> Vec<Polygon> {
    left.extend(right.into_iter().rev());
    left.simplify_shape(FillRule::NonZero)
}

fn through(a: &End, b: &End, outer: bool) -> Vec<Polygon> {
    let edge = if outer { Edge::Outer } else { Edge::Curb };
    between(
        follow(a, edge(0), b, edge(1)),
        follow(a, edge(1), b, edge(0)),
    )
}

fn world(frame: &Frame, mut polygons: Vec<Polygon>) -> Vec<Polygon> {
    for p in polygons.iter_mut().flatten().flatten() {
        *p = frame.world(*p);
    }
    polygons
}

fn center(lines: &[(MarkingKind, f64)]) -> Option<isize> {
    let mut centers = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.0 == MarkingKind::Center);
    let i = centers.next()?.0;
    centers.next().is_none().then_some(i as isize)
}

/// If both sides widen by unequal amounts, neither curb anchors the through
/// lanes. Match their dividers in local metres before comparing curb shifts.
/// The two arms face opposite ways, so their offsets have opposite signs.
fn matching_dividers(a: &[(MarkingKind, f64)], b: &[(MarkingKind, f64)]) -> Option<isize> {
    let (narrow, wide, sign) = if a.len() <= b.len() {
        (a, b, 1)
    } else {
        (b, a, -1)
    };
    if narrow.is_empty() || wide.len() < narrow.len() + 2 {
        return None;
    }
    wide.windows(narrow.len())
        .position(|window| {
            window
                .iter()
                .zip(narrow)
                .all(|(&(k, x), &(l, y))| k == l && (x + y).abs() < 0.01)
        })
        .map(|i| sign * i as isize)
}

fn width_step(a: &End, b: &End) -> f64 {
    let left = (a.curb[0] - b.curb[1]).abs();
    let right = (a.curb[1] - b.curb[0]).abs();
    left.max(right)
        .max((a.outer[0] - b.outer[1]).abs())
        .max((a.outer[1] - b.outer[0]).abs())
}
fn taper_length(a: &End, b: &End, bend: f64) -> f64 {
    let half = a.outer.into_iter().chain(b.outer).fold(0., f64::max);
    let (rate, most) = if a.class == RoadClass::Fast && b.class == RoadClass::Fast {
        (10., 45.)
    } else {
        (4., 20.)
    };
    (width_step(a, b) * rate + half * bend.tan() + 0.01).min(most)
}

fn continuation(a: &mut End, b: &mut End, bend: f64, frame: &Frame) -> Option<Junction> {
    let left = (a.curb[0] - b.curb[1]).abs();
    let right = (a.curb[1] - b.curb[0]).abs();
    let step = width_step(a, b);
    if step < 0.2 && bend < 2_f64.to_radians() {
        return None;
    }
    let taper = taper_length(a, b, bend);
    a.trim = taper.min(a.limit);
    b.trim = taper.min(b.limit);
    let carriageway = between(
        curve(a, a.curb[0], b, -b.curb[1]),
        curve(a, -a.curb[1], b, b.curb[0]),
    );
    if carriageway.len() != 1 {
        return None;
    }
    let mut result = Junction {
        trims: vec![a.trim, b.trim],
        carriageway: world(frame, carriageway),
        ..Junction::default()
    };
    // Look across both ends from the same side of the road.
    b.markings.reverse();
    // Side strips can end where a driving lane opens. Never pair a
    // parking or cycle edge with the new lane divider.
    let first = &mut std::mem::take(&mut a.markings);
    let second = &mut std::mem::take(&mut b.markings);
    for kind in [MarkingKind::Parking, MarkingKind::Cycle] {
        for side in [false, true] {
            let edge = |lines: &[(MarkingKind, f64)], reverse: bool| {
                lines
                    .iter()
                    .find(|&&(k, x)| k == kind && (x > 0.) == (side != reverse))
                    .map(|l| l.1)
            };
            if let (Some(x), Some(y)) = (edge(first, false), edge(second, true)) {
                result.markings.push((kind, frame.line(&curve(a, x, b, y))));
            }
        }
        first.retain(|l| l.0 != kind);
        second.retain(|l| l.0 != kind);
    }
    let diff = second.len() as isize - first.len() as isize;
    let shift = if let (Some(i), Some(j)) = (center(first), center(second)) {
        j - i
    } else if let Some(aligned) = matching_dividers(first, second) {
        aligned
    } else if (left - right).abs() < 0.2 {
        diff / 2
    } else if left < right {
        0
    } else {
        diff
    };
    for (i, &(kind, x)) in first.iter().enumerate() {
        if let Some(&(_, y)) = i.checked_add_signed(shift).and_then(|j| second.get(j)) {
            result.markings.push((kind, frame.line(&curve(a, x, b, y))));
        }
    }
    for side in [0, 1] {
        let first = edge_strips(a, side);
        let second = edge_strips(b, 1 - side);
        if first.len() == second.len()
            && first
                .iter()
                .zip(&second)
                .all(|(p, q)| std::mem::discriminant(&p.0) == std::mem::discriminant(&q.0))
        {
            for ((kind, l, r), (_, x, y)) in first.into_iter().zip(second) {
                let strip = between(curve(a, l, b, y), curve(a, r, b, x));
                result.strips.push((kind, world(frame, strip)));
            }
        } else {
            half_strips(a, b, side, &first, frame, &mut result);
            half_strips(b, a, 1 - side, &second, frame, &mut result);
        }
    }
    Some(result)
}

fn gap(a: &End, b: &End) -> f64 {
    (b.angle - a.angle).rem_euclid(TAU)
}

/// The corner between each arm and the next counterclockwise.
type Corners = Vec<Option<Corner>>;

fn boundary(ends: &[End], corners: &Corners, outer: bool) -> Vec<Polygon> {
    let mut ring = Ring::new();
    for (i, (a, corner)) in ends.iter().zip(corners).enumerate() {
        let b = &ends[(i + 1) % ends.len()];
        let (x, y) = if outer {
            (Edge::Outer(0), Edge::Outer(1))
        } else {
            (Edge::Curb(0), Edge::Curb(1))
        };
        ring.extend(match corner {
            Some(c) => round(a, x, b, y, *c),
            None if opposite(a, b) => follow(a, x, b, y),
            None => arc(a.at(x, a.trim), b.at(y, b.trim)),
        });
    }
    let mut pieces = ring.simplify_shape(FillRule::NonZero);
    // Opposing arms need a full-width path through the intersection, even
    // when an oblique side road would otherwise pinch its corners.
    for (i, a) in ends.iter().enumerate() {
        for b in &ends[i + 1..] {
            if opposite(a, b) {
                pieces.extend(through(a, b, outer));
            }
        }
    }
    // Curves on short or sharply angled arms can fold over. The arms themselves always
    // reach the node.
    pieces.extend(stubs(ends, outer));
    pieces.simplify_shape(FillRule::NonZero)
}

/// Each arm between the node and its cut.
fn stubs(ends: &[End], outer: bool) -> Vec<Polygon> {
    ends.iter()
        .filter(|e| e.trim > 0.01)
        .flat_map(|e| {
            let [l, r] = e.width(outer);
            between(
                e.edge(Edge::At(l), 0., e.trim),
                e.edge(Edge::At(-r), 0., e.trim),
            )
        })
        .collect()
}

/// Drop the crumbs that nearly touching curves leave behind. A corner that reaches past a
/// short arm may stay a piece of its own: the arm's asphalt joins it to the rest.
fn without_crumbs(mut asphalt: Vec<Polygon>) -> Option<Vec<Polygon>> {
    if asphalt.len() > 1 {
        asphalt.retain(|p| polygons_area(std::slice::from_ref(p)) > 0.5);
    }
    (!asphalt.is_empty()).then_some(asphalt)
}

/// Cut each arm back to where its corners start. At a sharp angle the road that passes
/// keeps its lanes, and the one that joins gives way until the two are apart.
fn cut_corners(ends: &mut [End], corners: [&Corners; 2]) {
    let passes = ends.iter().map(|e| e.passes(ends)).collect::<Vec<_>>();
    for corners in corners {
        for (i, corner) in corners.iter().enumerate() {
            let Some(corner) = corner else { continue };
            let j = (i + 1) % ends.len();
            let sharp = gap(&ends[i], &ends[j]) < 50_f64.to_radians();
            let width = |e: &End| e.curb[0] + e.curb[1];
            for (k, other, s) in [(i, j, corner.arc[0]), (j, i, corner.arc[1])] {
                let main = passes[k] && !passes[other]
                    || passes[k] == passes[other] && width(&ends[k]) > width(&ends[other]) + 1.;
                let s = if sharp && main { s.min(SHARP_CUT) } else { s };
                ends[k].trim = ends[k].trim.max(s).min(ends[k].limit);
            }
        }
    }
}

/// Join arms at their common endpoint. Only commit trims for a single connected
/// carriageway. On closely spaced junctions the corner curves can cross and
/// leave separate pieces of asphalt, in which case the roads keep their ends.
pub fn junction(arms: &[Arm<'_>]) -> Option<Junction> {
    at_split(arms, None, None).map(|(junction, _)| junction)
}

pub(super) fn at_split(
    arms: &[Arm<'_>],
    split: Option<&crate::divided::Split>,
    groups: Option<&crate::connectivity::Groups>,
) -> Option<(Junction, Option<[usize; 2]>)> {
    let structure = crate::Structure::shared(arms.iter().map(|arm| &arm.section.structure));
    let (mut result, median) = build_junction(
        arms,
        structure.kind == crate::StructureKind::Bridge,
        split,
        groups,
    )?;
    result.structure = structure;
    Some((result, median))
}

fn build_junction(
    arms: &[Arm<'_>],
    bridge: bool,
    split: Option<&crate::divided::Split>,
    groups: Option<&crate::connectivity::Groups>,
) -> Option<(Junction, Option<[usize; 2]>)> {
    let first = arms.first()?;
    let origin = *if first.at_start {
        first.line.first()
    } else {
        first.line.last()
    }?;
    let frame = Frame::new(split.map_or(origin, |s| s.origin));
    let mut ends = arms
        .iter()
        .enumerate()
        .map(|(i, &arm)| End::new(i, arm, &frame, split.map(|s| s.angles[i])))
        .collect::<Option<Vec<_>>>()?;
    if ends.len() < 2 {
        return None;
    }
    if let [a, b] = ends.as_mut_slice() {
        let bend = (gap(a, b) - PI).abs();
        if bend <= 35_f64.to_radians() {
            let mut j = continuation(a, b, bend, &frame)?;
            if bridge {
                j.edges = vec![
                    frame.line(&curve(a, a.outer[0], b, -b.outer[1])),
                    frame.line(&curve(a, -a.outer[1], b, b.outer[0])),
                ];
            }
            return Some((j, None));
        }
    }
    ends.sort_by(|a, b| a.angle.total_cmp(&b.angle));
    // At a median the two inner edges already meet. Keep the join on the
    // parallel stretch, or its cubic pulls both sets of lanes back together.
    if let Some(split) = split {
        for end in &mut ends {
            end.limit = end.limit.min(split.straight - 0.01);
        }
    }
    let corners = |ends: &[End], outer| -> Corners {
        if split.is_some() {
            return vec![None; ends.len()];
        }
        (0..ends.len())
            .map(|i| corner(&ends[i], &ends[(i + 1) % ends.len()], outer))
            .collect()
    };
    let curbs = corners(&ends, false);
    // Without sidewalks the asphalt is the whole street.
    let paved = ends.iter().all(End::all_asphalt);
    let outers = if paved {
        curbs.clone()
    } else {
        corners(&ends, true)
    };
    cut_corners(&mut ends, [&curbs, &outers]);
    let mut median = None;
    let mut result = if ends.len() >= 3
        && let Some(single) = ends
            .iter()
            .position(|a| ends.iter().all(|b| a.index == b.index || opposite(a, b)))
    {
        let mut j = fork(
            &mut ends,
            single,
            &frame,
            bridge,
            [&curbs, &outers],
            groups,
            split.map_or(&[][..], |s| &s.seam),
        )?;
        if ends.len() == 3 {
            let out = &ends[(single + 1) % 3];
            let back = &ends[(single + 2) % 3];
            if let Some(lines) = median_lines(&ends[single], out, back) {
                j.markings
                    .retain(|(kind, _)| !matches!(kind, MarkingKind::Lane | MarkingKind::Center));
                j.markings.extend(
                    lines
                        .into_iter()
                        .map(|(kind, line)| (kind, frame.line(&line))),
                );
                median = Some([out.index, back.index]);
            }
        }
        j
    } else {
        intersection(&ends, &frame, bridge, [&curbs, &outers])?
    };
    result.overflows = [&curbs, &outers].into_iter().any(|corners| {
        corners.iter().enumerate().any(|(i, c)| {
            c.is_some_and(|c| {
                c.arc[0] > ends[i].trim + 0.01 || c.arc[1] > ends[(i + 1) % ends.len()].trim + 0.01
            })
        })
    });
    // Forks can change the trims, and their lane counts need not match for
    // a cycle or bus lane to have one clear continuation across the split.
    connect_strips(&ends, &curbs, arms, &frame, &mut result);
    Some((result, median))
}

fn intersection(
    ends: &[End],
    frame: &Frame,
    bridge: bool,
    [curbs, outers]: [&Corners; 2],
) -> Option<Junction> {
    let asphalt = boundary(ends, curbs, false);
    let (outline, carriageway, sidewalk) = if ends.iter().all(End::all_asphalt) {
        (asphalt.clone(), without_crumbs(asphalt)?, Vec::new())
    } else {
        let outline = boundary(ends, outers, true);
        let asphalt = asphalt.overlay(&outline, OverlayRule::Intersect, FillRule::NonZero);
        let carriageway = without_crumbs(asphalt)?;
        let sidewalk = corners(&outline, &carriageway);
        (outline, carriageway, sidewalk)
    };
    let mut trims = vec![0.; ends.len()];
    for e in ends {
        trims[e.index] = e.trim;
    }
    Some(Junction {
        trims,
        edges: if bridge {
            deck_edges(frame, ends, &outline)
        } else {
            Vec::new()
        },
        carriageway: world(frame, carriageway),
        sidewalk: world(frame, sidewalk),
        markings: main_road(ends)
            .into_iter()
            .map(|(kind, line)| (kind, frame.line(&line)))
            .collect(),
        ..Junction::default()
    })
}

/// Lane lines carry on past driveways and other side roads without markings.
fn main_road(ends: &[End]) -> Vec<(MarkingKind, Ring)> {
    let marked = ends.iter().filter(|e| e.marked).collect::<Vec<_>>();
    let [a, b] = marked[..] else {
        return Vec::new();
    };
    if ends.len() < 3 || !opposite(a, b) {
        return Vec::new();
    }
    // A cross street can be unmarked on both sides. Leave its
    // carriageway open for turns across the marked road.
    let cross = ends.iter().any(|c| {
        !c.marked
            && !c.lanes.is_empty()
            && ends
                .iter()
                .any(|d| !d.marked && !d.lanes.is_empty() && opposite(c, d))
    });
    pair_markings(&a.markings, &b.markings)
        .into_iter()
        .filter(|&(kind, ..)| !cross || kind != MarkingKind::Lane)
        .map(|(kind, x, y)| (kind, follow(a, Edge::At(x), b, Edge::At(y))))
        .collect()
}

/// Match the lines of two road ends facing each other: all of them if the roads agree,
/// otherwise the lines between travel lanes. The second road's offsets keep its own view.
fn pair_markings(
    a: &[(MarkingKind, f64)],
    b: &[(MarkingKind, f64)],
) -> Vec<(MarkingKind, f64, f64)> {
    let pair = |a: &[(MarkingKind, f64)], b: &[(MarkingKind, f64)]| {
        (a.len() == b.len() && a.iter().zip(b).all(|(p, q)| p.0 == q.0)).then(|| {
            a.iter()
                .zip(b)
                .map(|(p, q)| (p.0, p.1, q.1))
                .collect::<Vec<_>>()
        })
    };
    let b = b.iter().rev().copied().collect::<Vec<_>>();
    pair(a, &b)
        .or_else(|| {
            let travel = |lines: &[(MarkingKind, f64)]| {
                lines
                    .iter()
                    .copied()
                    .filter(|l| {
                        matches!(
                            l.0,
                            MarkingKind::Center | MarkingKind::Lane | MarkingKind::Bus
                        )
                    })
                    .collect::<Vec<_>>()
            };
            pair(&travel(a), &travel(&b))
        })
        .unwrap_or_default()
}

/// Carry cycle and bus lanes across the junction: straight on, and for cycle lanes also
/// round the inside corner they share a curb with. Offsets are relative to the outward
/// tangent, so the far arm must use the opposite side.
fn connect_strips(
    ends: &[End],
    curbs: &Corners,
    arms: &[Arm<'_>],
    frame: &Frame,
    result: &mut Junction,
) {
    use crate::Direction;
    let mut lanes = Vec::new();
    for (at, end) in ends.iter().enumerate() {
        for &(kind, left, right) in &end.strips {
            let (PartKind::CycleTrack(dir) | PartKind::CycleLane(dir) | PartKind::Bus(dir)) = kind
            else {
                continue;
            };
            let arm = arms[end.index];
            let outward = if arm.at_start { dir } else { dir.reverse() };
            lanes.push((at, kind, left, right, outward));
        }
    }
    let bus = |kind: PartKind| matches!(kind, PartKind::Bus(_));
    let level = |end: &End| arms[end.index].section.structure.level();
    let straight = |i: usize, j: usize| {
        let ((p, kind, l, r, d), (q, other, x, y, e)) = (lanes[i], lanes[j]);
        let (a, b) = (&ends[p], &ends[q]);
        p != q
            && bus(kind) == bus(other)
            && (l + r).is_sign_positive() != (x + y).is_sign_positive()
            && (d == Direction::Both || e == Direction::Both || d != e)
            && level(a) == level(b)
            && opposite(a, b)
    };
    let mut strips = Vec::new();
    for (i, &(p, kind, l, r, d)) in lanes.iter().enumerate() {
        for (j, &(q, other, x, y, e)) in lanes.iter().enumerate() {
            let (a, b) = (&ends[p], &ends[q]);
            if i < j && straight(i, j) {
                // Bus lanes join only one for one. Several cycle lanes can merge into one.
                let one = |i| (0..lanes.len()).filter(|&j| straight(i, j)).count() == 1;
                if !bus(kind) || (one(i) && one(j)) {
                    strips.push((
                        kind,
                        follow(a, Edge::At(l), b, Edge::At(y)),
                        follow(a, Edge::At(r), b, Edge::At(x)),
                    ));
                }
            }
            // The left side of an arm shares its corner with the next one's right side.
            if let Some(corner) = curbs[p]
                && q == (p + 1) % ends.len()
                && !bus(kind)
                && !bus(other)
                && l + r > 0.
                && x + y < 0.
                && (d == Direction::Both || e == Direction::Both || d != e)
                && level(a) == level(b)
                && (30_f64.to_radians()..145_f64.to_radians()).contains(&gap(a, b))
            {
                strips.push((
                    kind,
                    round(a, Edge::At(l), b, Edge::At(y), corner),
                    round(a, Edge::At(r), b, Edge::At(x), corner),
                ));
            }
        }
    }
    let areas = strips
        .iter()
        .map(|(_, left, right)| between(left.clone(), right.clone()))
        .collect::<Vec<_>>();
    // Where lanes part or merge, leave only the outside of their union dashed.
    let inner = areas
        .iter()
        .map(|area| area.outline(&OutlineStyle::new(-0.05)))
        .collect::<Vec<_>>();
    let rule = ClipRule {
        invert: true,
        boundary_included: false,
    };
    for (i, ((kind, left, right), area)) in strips.into_iter().zip(areas).enumerate() {
        result.strips.push((kind, world(frame, area)));
        if bus(kind) {
            continue;
        }
        let others = inner
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .flat_map(|(_, area)| area.iter().cloned())
            .collect::<Vec<_>>();
        for edge in [left, right] {
            let pieces = if others.is_empty() {
                vec![edge]
            } else {
                edge.clip_by(&others, FillRule::NonZero, rule)
            };
            for piece in pieces.iter().filter(|p| line_length(p) > 0.3) {
                result
                    .markings
                    .push((MarkingKind::CycleCrossing, frame.line(piece)));
            }
        }
    }
}

// A union can split a cut into several pieces. Test both vertices against
// the full cut in local metres before converting the outline back to world units.
fn deck_edges(frame: &Frame, ends: &[End], outline: &[Polygon]) -> Vec<Ring> {
    let cuts = ends
        .iter()
        .map(|e| (e.endpoint(e.outer[0]).0, e.endpoint(-e.outer[1]).0))
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for ring in outline.iter().flatten() {
        let mut edge = Vec::new();
        for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            if distance(a, b) < 1e-9 {
                continue;
            }
            if cuts.iter().any(|&(p, q)| {
                let on = |r: [f64; 2]| {
                    let u = q[0] - p[0];
                    let v = q[1] - p[1];
                    let t = (((r[0] - p[0]) * u + (r[1] - p[1]) * v) / (u * u + v * v).max(1e-12))
                        .clamp(0., 1.);
                    distance(r, [p[0] + u * t, p[1] + v * t]) < 0.001
                };
                on(a) && on(b)
            }) {
                if !edge.is_empty() {
                    edges.push(std::mem::take(&mut edge));
                }
                continue;
            }
            if edge.is_empty() {
                edge.push(frame.world(a));
            }
            edge.push(frame.world(b));
        }
        if !edge.is_empty() {
            edges.push(edge);
        }
    }
    edges
}

fn edge_strips(arm: &End, side: usize) -> Vec<(PartKind, f64, f64)> {
    arm.strips
        .iter()
        .copied()
        .filter(|&(_, l, r)| ((l + r) >= 0.) == (side == 0))
        .collect()
}

/// Where strips change kind, carry each up to the middle of the taper at
/// its original distance from the curb.
fn half_strips(
    a: &End,
    b: &End,
    side: usize,
    strips: &[(PartKind, f64, f64)],
    frame: &Frame,
    result: &mut Junction,
) {
    let sign = if side == 0 { 1. } else { -1. };
    let curb = sign * a.curb[side];
    let start = a.endpoint(curb).0;
    let end = b.endpoint(-sign * b.curb[1 - side]).0;
    let length = distance(start, end);
    if length < 0.01 {
        return;
    }
    let middle = [0, 1].map(|i| f64::midpoint(start[i], end[i]));
    let tangent = [0, 1].map(|i| (start[i] - end[i]) / length);
    let at = |offset| beside(middle, tangent, offset - curb);
    for &(kind, l, r) in strips {
        let poly = between(vec![a.endpoint(l).0, at(l)], vec![a.endpoint(r).0, at(r)]);
        result.strips.push((kind, world(frame, poly)));
    }
}

/// The share of a fork's single road that a branch uses, as left and right offsets, and
/// whether it includes the road's outer edges.
struct Share {
    range: [f64; 2],
    outside: [bool; 2],
}

/// Give each branch the lanes it continues, from left to right. When the counts do not add
/// up, the widest and straightest branch is the main road and the others leave or join at
/// its side.
fn shares(a: &End, branches: &[&End], groups: Option<&crate::connectivity::Groups>) -> Vec<Share> {
    let total = a.lanes.len();
    let counts = branches
        .iter()
        .map(|b| b.lanes.len().clamp(1, total.max(1)))
        .collect::<Vec<_>>();
    let main = (0..branches.len())
        .min_by(|&i, &j| {
            let bend = |i: usize| (gap(a, branches[i]) - PI).abs();
            counts[j].cmp(&counts[i]).then(bend(i).total_cmp(&bend(j)))
        })
        .unwrap_or(0);
    let exact = counts.iter().sum::<usize>() == total;
    // A lane can feed either branch. Keep the two outside curbs and reject
    // assignments with gaps or overlapping interior dividers.
    let groups = groups.filter(|g| {
        g.fan.is_none()
            && g.trunk == a.index
            && g.starts[branches[0].index] == 0
            && g.starts[branches[branches.len() - 1].index] + counts[counts.len() - 1] == total
            && branches.windows(2).all(|pair| {
                let [b, c] = [pair[0], pair[1]];
                let end = g.starts[b.index] + b.lanes.len();
                let next = g.starts[c.index];
                next == end || (!exact && next + 1 == end)
            })
    });
    let mut next = 0;
    counts
        .iter()
        .enumerate()
        .map(|(i, &n)| {
            let first = if let Some(g) = groups {
                g.starts[branches[i].index]
            } else if exact {
                next
            } else if i < main || (i == main && main == 0) {
                0
            } else if i > main || main + 1 == counts.len() {
                total.saturating_sub(n)
            } else {
                total.saturating_sub(n) / 2
            };
            next += n;
            let outside = [first == 0, first + n >= total];
            Share {
                range: [
                    if outside[0] {
                        a.curb[0]
                    } else {
                        a.lanes[first][0]
                    },
                    if outside[1] {
                        -a.curb[1]
                    } else {
                        a.lanes[first + n - 1][1]
                    },
                ],
                outside,
            }
        })
        .collect()
}

/// A mapped carriageway can fan out from a shared node before running
/// parallel to the trunk. End the curve on that parallel stretch so the
/// diagonal at the node cannot pull the lanes back towards the median.
fn median_cut(axis: &[[f64; 2]], trunk: f64, cut: f64, limit: f64) -> f64 {
    let alignment = |s| {
        let (_, d) = sample(axis, s);
        -(trunk.cos() * d[0] + trunk.sin() * d[1])
    };
    if alignment(cut) >= 12_f64.to_radians().cos() {
        return cut;
    }
    (1..=20)
        .map(f64::from)
        .take_while(|&s| s <= limit)
        .find(|&s| s > cut && alignment(s) >= 6_f64.to_radians().cos())
        .unwrap_or(cut)
}

fn widen_median(ends: &mut [End], single: usize, order: &[usize], taper: f64) {
    let trunk = &ends[single];
    if let [out, back] = *order
        && !trunk.traffic.contains(&0)
        && ends[out].traffic[0] == 0
        && ends[back].traffic[1] == 0
        && ends[out].traffic[1] > trunk.traffic[0]
        && ends[back].traffic[0] > trunk.traffic[1]
    {
        let angle = trunk.angle;
        for i in [out, back] {
            let e = &mut ends[i];
            e.trim = median_cut(&e.axis, angle, e.trim.max(taper).min(e.limit), e.limit);
        }
    }
}

/// A split or merge has no inside corner between its branches. Join each branch to the
/// lanes it continues, and close the wedge between neighbours up to the nose.
fn fork(
    ends: &mut [End],
    single: usize,
    frame: &Frame,
    bridge: bool,
    [curbs, outers]: [&Corners; 2],
    groups: Option<&crate::connectivity::Groups>,
    seam: &[[f64; 2]],
) -> Option<Junction> {
    let count = ends.len();
    let order = (1..count).map(|i| (single + i) % count).collect::<Vec<_>>();
    let shares = {
        let branches = order.iter().map(|&i| &ends[i]).collect::<Vec<_>>();
        shares(&ends[single], &branches, groups)
    };
    // Taper over the distance each branch has to move sideways or change its width.
    let mut taper = 0_f64;
    for (&i, share) in order.iter().zip(&shares) {
        let (a, b) = (&ends[single], &ends[i]);
        let step = (share.range[0] - b.curb[1])
            .abs()
            .max((share.range[1] + b.curb[0]).abs());
        let bend = (gap(a, b) - PI).abs();
        let half = (share.range[0] - share.range[1]) / 2.;
        let rate = if a.class == RoadClass::Fast { 8. } else { 4. };
        taper = taper.max((step * rate + half * bend.tan() + 0.01).min(20.));
    }
    widen_median(ends, single, &order, taper);
    let mut trims = vec![0.; count];
    for e in &mut *ends {
        e.trim = e.trim.max(taper.min(e.limit));
        trims[e.index] = e.trim;
    }
    let ends = &*ends;
    let a = &ends[single];
    let area = |outer: bool| {
        let corners = if outer { outers } else { curbs };
        let mut pieces = Vec::<Polygon>::new();
        let mut sides = Vec::new();
        for (&i, share) in order.iter().zip(&shares) {
            let b = &ends[i];
            let [mut l, mut r] = share.range;
            let width = b.width(outer);
            if outer && share.outside[0] {
                l = a.outer[0];
            }
            if outer && share.outside[1] {
                r = -a.outer[1];
            }
            let left = curve(a, l, b, -width[1]);
            let right = curve(a, r, b, width[0]);
            pieces.extend(between(left.clone(), right.clone()));
            sides.push((left, right));
        }
        for (k, pair) in order.windows(2).enumerate() {
            let [i, j] = [pair[0], pair[1]];
            // The left edge of a branch faces the next one's right edge.
            let (x, y) = if outer {
                (Edge::Outer(0), Edge::Outer(1))
            } else {
                (Edge::Curb(0), Edge::Curb(1))
            };
            if let Some(corner) = corners[i] {
                let mut ring = sides[k].1.clone();
                ring.extend(round(&ends[i], x, &ends[j], y, corner));
                ring.extend(sides[k + 1].0.iter().rev());
                pieces.extend(ring.simplify_shape(FillRule::NonZero));
            }
        }
        pieces.simplify_shape(FillRule::NonZero)
    };
    let paved = ends.iter().all(End::all_asphalt);
    let carriageway = area(false);
    let (outline, carriageway) = if paved {
        (carriageway.clone(), carriageway)
    } else {
        let outline = area(true);
        let asphalt = carriageway.overlay(&outline, OverlayRule::Intersect, FillRule::NonZero);
        (outline, asphalt)
    };
    let (outline, carriageway) = if carriageway.len() == 1 {
        (outline, carriageway)
    } else {
        // Branches that bend hard right at the node: join them through it as well.
        let union = |a: Vec<Polygon>, b| a.overlay(&b, OverlayRule::Union, FillRule::NonZero);
        let outline = union(outline, stubs(ends, true));
        let asphalt = union(area(false), stubs(ends, false));
        let asphalt = asphalt.overlay(&outline, OverlayRule::Intersect, FillRule::NonZero);
        (outline, without_crumbs(asphalt)?)
    };
    let sidewalk = if paved {
        Vec::new()
    } else {
        corners(&outline, &carriageway)
    };
    Some(Junction {
        trims,
        edges: if bridge {
            deck_edges(frame, ends, &outline)
        } else {
            Vec::new()
        },
        carriageway: world(frame, carriageway),
        sidewalk: world(frame, sidewalk),
        markings: groups
            .and_then(|g| merge_markings(a, ends, &order, g))
            .unwrap_or_else(|| fork_markings(a, ends, &order, &shares, seam))
            .into_iter()
            .map(|(kind, line)| (kind, frame.line(&line)))
            .collect(),
        ..Junction::default()
    })
}

/// A wider carriageway can overlap the opposite share of the asphalt at a
/// median. Its dividers must still come from its own direction of travel.
fn median_lines(a: &End, out: &End, back: &End) -> Option<Vec<(MarkingKind, Ring)>> {
    if a.traffic.contains(&0)
        || a.traffic.iter().sum::<usize>() != a.lanes.len()
        || out.traffic != [0, out.lanes.len()]
        || back.traffic != [back.lanes.len(), 0]
        || out.lanes.is_empty()
        || back.lanes.is_empty()
        || a.traffic == [out.lanes.len(), back.lanes.len()]
    {
        return None;
    }
    let center = a.markings.iter().position(|m| m.0 == MarkingKind::Center)?;
    let mut lines = Vec::new();
    let divider = a.markings[center].1;
    for (branch, own, other, left, right) in [
        (out, &a.markings[..center], back, divider, -a.curb[1]),
        (back, &a.markings[center + 1..], out, a.curb[0], divider),
    ] {
        let pairs = pair_markings(own, &branch.markings);
        if pairs.is_empty() {
            continue;
        }
        // The curb curves can overlap on a shallow fork. Stop the divider
        // before it runs across the opposing carriageway.
        let mask = between(
            curve(a, left, other, -other.curb[1]),
            curve(a, right, other, other.curb[0]),
        );
        for (kind, x, y) in pairs {
            if kind != MarkingKind::Lane {
                continue;
            }
            let line = curve(a, x, branch, y);
            let start = line[0];
            let rule = ClipRule {
                invert: true,
                boundary_included: false,
            };
            if let Some(piece) = line
                .clip_by(&mask, FillRule::NonZero, rule)
                .into_iter()
                .find(|p| distance(p[0], start).min(distance(p[p.len() - 1], start)) < 0.01)
            {
                lines.push((kind, piece));
            }
        }
    }
    Some(lines)
}

/// Keep the pieces attached to the roads. A shared divider starts
/// inside the other branch, where rounding can leave a stray sliver.
fn clip_fork_divider(
    result: &mut Vec<(MarkingKind, Ring)>,
    kind: MarkingKind,
    line: &Ring,
    mask: &[Polygon],
    shared: bool,
) {
    let rule = ClipRule {
        invert: true,
        boundary_included: false,
    };
    let (start, end) = (line[0], line[line.len() - 1]);
    let pieces = line.clip_by(&mask, FillRule::NonZero, rule);
    for piece in pieces {
        let touches = |q| distance(piece[0], q).min(distance(piece[piece.len() - 1], q)) < 0.01;
        if touches(end) || (!shared && touches(start)) {
            result.push((kind, piece));
        }
    }
}

/// A branch continuing into the middle lanes of a wider road keeps
/// its dividers. Where the other approach fans out across those lanes,
/// stop its dividers at the edge of the continuing traffic.
fn merge_markings(
    a: &End,
    ends: &[End],
    order: &[usize],
    g: &crate::connectivity::Groups,
) -> Option<Vec<(MarkingKind, Ring)>> {
    let fan = g.fan?;
    if g.trunk != a.index || order.len() != 2 {
        return None;
    }
    let (b, c) = if ends[order[0]].index == fan {
        (&ends[order[1]], &ends[order[0]])
    } else {
        (&ends[order[0]], &ends[order[1]])
    };
    let start = g.starts[b.index];
    let end = start + b.lanes.len();
    if start == 0 || end >= a.lanes.len() || b.lanes.len() < 2 || c.lanes.len() + 1 != a.lanes.len()
    {
        return None;
    }
    let (l, r) = (a.lanes[start][0], a.lanes[end - 1][1]);
    let own = a
        .markings
        .iter()
        .copied()
        .filter(|m| m.1 < l - 0.1 && m.1 > r + 0.1)
        .collect::<Vec<_>>();
    let mut result = pair_markings(&own, &b.markings)
        .into_iter()
        .map(|(k, x, y)| (k, curve(a, x, b, y)))
        .collect::<Vec<_>>();
    if result.is_empty() {
        return None;
    }
    let mask = between(curve(a, l, b, -b.curb[1]), curve(a, r, b, b.curb[0]));
    let others = a
        .markings
        .iter()
        .copied()
        .filter(|m| m.1 >= l - 0.1 || m.1 <= r + 0.1)
        .collect::<Vec<_>>();
    for (kind, x, y) in pair_markings(&others, &c.markings) {
        if kind != MarkingKind::Lane {
            return None;
        }
        clip_fork_divider(&mut result, kind, &curve(a, x, c, y), &mask, true);
    }
    Some(result)
}

/// Lane lines through a fork: each branch's own, and the ones between branches.
fn fork_markings(
    a: &End,
    ends: &[End],
    order: &[usize],
    shares: &[Share],
    seam: &[[f64; 2]],
) -> Vec<(MarkingKind, Ring)> {
    let one_way =
        (0..2).any(|d| a.traffic[d] == 0 && order.iter().all(|&i| ends[i].traffic[1 - d] == 0));
    let mut result = Vec::new();
    for (&i, share) in order.iter().zip(shares) {
        let b = &ends[i];
        let [l, r] = share.range;
        let own = a
            .markings
            .iter()
            .copied()
            .filter(|m| m.1 < l - 0.1 && m.1 > r + 0.1)
            .collect::<Vec<_>>();
        for (kind, x, y) in pair_markings(&own, &b.markings) {
            // A short branch can end at a driveway before it clears a
            // disappearing middle lane. A divider ending in that gap would
            // sweep across the through lane and back again.
            if kind == MarkingKind::Lane && b.trim >= b.limit && shares.len() == 2 {
                let p = b.endpoint(y).0;
                let offset = a.angle.cos() * p[1] - a.angle.sin() * p[0];
                if offset < shares[0].range[1] && offset > shares[1].range[0] {
                    continue;
                }
            }
            let line = curve(a, x, b, y);
            // At a bend one approach can be trimmed well past the
            // taper. A shortcut across its lanes is not a divider.
            if kind == MarkingKind::Lane && one_way && b.trim > 20. && b.trim > 3. * a.trim {
                let lane = follow(a, Edge::At(x), b, Edge::At(y));
                if line.iter().any(|&p| project(&lane, p).0 > 1.) {
                    continue;
                }
            }
            if !matches!(kind, MarkingKind::Lane | MarkingKind::Center) {
                result.push((kind, line));
                continue;
            }
            let mut mask = Vec::new();
            let mut shared = false;
            for (&j, other) in order.iter().zip(shares) {
                if i == j {
                    continue;
                }
                let [left, right] = other.range;
                let c = &ends[j];
                // A shared centre line on a two-way fork must not split
                // into two lines through the same patch of travel lanes.
                // At a one-way fork even an outside divider can swing
                // across the other branch when the branches share a lane.
                // At a two-way fork an incoming branch on the left
                // crosses the opposing half of the road before merging.
                if !a.traffic.contains(&0)
                    && !b.traffic.contains(&0)
                    && c.traffic.contains(&0)
                    && other.outside[0] != other.outside[1]
                    && ((other.outside[0] && c.traffic[1] == 0)
                        || (other.outside[1] && c.traffic[0] == 0))
                {
                    mask.extend(between(
                        curve(a, a.curb[0], c, -c.curb[1]),
                        curve(a, -a.curb[1], c, c.curb[0]),
                    ));
                }
                let adjacent = (l - right).abs() < 0.1 || (r - left).abs() < 0.1;
                let overlap = shares.len() == 2 && l > right && r < left;
                if x < left - 0.1 && x > right + 0.1 {
                    shared = true;
                } else if !(one_way && adjacent || overlap && kind == MarkingKind::Lane) {
                    continue;
                }
                // A short branch can end its taper before the other
                // divider clears it. Include the approach up to the
                // far cut, following its actual bend.
                if (overlap || b.trim > c.length) && kind == MarkingKind::Lane {
                    let end = b.trim.max(c.trim).min(line_length(&c.axis));
                    mask.extend(between(
                        c.edge(Edge::Curb(0), 0., end),
                        c.edge(Edge::Curb(1), 0., end),
                    ));
                }
                mask.extend(between(
                    curve(a, left, c, -c.curb[1]),
                    curve(a, right, c, c.curb[0]),
                ));
            }
            if mask.is_empty() {
                result.push((kind, line));
            } else {
                clip_fork_divider(&mut result, kind, &line, &mask, shared);
            }
        }
    }
    branch_dividers(&mut result, a, ends, order, shares, seam);
    result
}

/// The line between two branches runs up to the point where they part.
fn branch_dividers(
    result: &mut Vec<(MarkingKind, Ring)>,
    a: &End,
    ends: &[End],
    order: &[usize],
    shares: &[Share],
    seam: &[[f64; 2]],
) {
    for (pair, share) in order.windows(2).zip(shares.windows(2)) {
        let (b, c) = (&ends[pair[0]], &ends[pair[1]]);
        let left = curve(a, share[0].range[1], b, b.width(false)[0]);
        let right = curve(a, share[1].range[0], c, -c.width(false)[1]);
        let start = left[0];
        if distance(start, right[0]) > 0.1 {
            continue;
        }
        let near = a.markings.iter().min_by(|p, q| {
            let off = |m: &(MarkingKind, f64)| distance(a.endpoint(m.1).0, start);
            off(p).total_cmp(&off(q))
        });
        let Some(&(kind, x)) = near.filter(|m| distance(a.endpoint(m.1).0, start) < 0.1) else {
            continue;
        };
        let mut line = vec![a.endpoint(x).0];
        // Branch trims can differ when a driveway cuts just one of the ways.
        // Their shared edge already follows the divider from the trunk node.
        if !seam.is_empty() {
            line.extend_from_slice(seam);
            result.push((kind, line));
            continue;
        }
        line.extend(
            left.iter()
                .zip(&right)
                .skip(1)
                .take_while(|(p, q)| distance(**p, **q) < 0.6)
                .map(|(p, q)| [0, 1].map(|i| f64::midpoint(p[i], q[i]))),
        );
        if line.len() > 1 {
            result.push((kind, line));
        }
    }
}

/// Drop points and slivers below a centimetre. They only come from rounding, and offsetting
/// them can take seconds for a single junction.
fn clean(areas: &mut Vec<Polygon>) {
    for ring in areas.iter_mut().flatten() {
        ring.dedup_by(|a, b| distance(*a, *b) < 0.01);
        if ring.len() > 1 && distance(ring[0], ring[ring.len() - 1]) < 0.01 {
            ring.pop();
        }
        remove_spikes(ring);
    }
    areas.retain(|p| p.first().is_some_and(|r| r.len() >= 3));
    for area in areas.iter_mut() {
        area.retain(|r| r.len() >= 3);
    }
    areas.retain(|p| polygons_area(std::slice::from_ref(p)) > 0.05);
}

/// Shrink and regrow sidewalk corners by 15 cm to remove slivers thinner
/// than 30 cm where a sidewalk ends, as in the Java profile. Regrowing a small notch can
/// shoot a needle over a metre long out of the sidewalk, so keep to the original shape.
fn corners(outline: &[Polygon], carriageway: &[Polygon]) -> Vec<Polygon> {
    let mut sidewalk = outline.overlay(&carriageway, OverlayRule::Difference, FillRule::NonZero);
    clean(&mut sidewalk);
    let style = |offset| OutlineStyle::new(offset).line_join(LineJoin::Miter(0.2));
    let mut result = sidewalk
        .outline(&style(-0.15))
        .outline(&style(0.15))
        .overlay(&sidewalk, OverlayRule::Intersect, FillRule::NonZero);
    clean(&mut result);
    result
}
