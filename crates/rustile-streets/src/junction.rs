//! Smooth joins between trimmed road ends, in metres around a shared node.
use crate::{
    CrossSection, Frame, MarkingKind, PartKind,
    markings::{beside, distance, sample},
};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{simplify::SimplifyShape, single::SingleFloatOverlay},
    mesh::float::{
        outline::offset::OutlineOffset,
        style::{LineJoin, OutlineStyle},
    },
};
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring, line_length};
use std::f64::consts::{PI, TAU};

/// A road touching the junction, with its original way orientation.
#[derive(Debug, Clone, Copy)]
pub struct Arm<'a> {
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
}

struct End {
    index: usize,
    line: Ring,
    angle: f64,
    trim: f64,
    limit: f64,
    // Left and right extents looking away from the node.
    outer: [f64; 2],
    curb: [f64; 2],
    markings: Vec<(MarkingKind, f64)>,
    strips: Vec<(PartKind, f64, f64)>,
}

impl End {
    fn new(index: usize, arm: Arm<'_>, frame: &Frame) -> Option<Self> {
        let mut line: Ring = arm.line.iter().map(|&p| frame.local(p)).collect();
        let mut parts = arm.section.parts.clone();
        let width = parts.iter().map(|p| p.width).sum::<f64>();
        let mut left = arm.section.line_offset;
        if !arm.at_start {
            line.reverse();
            parts.reverse();
            left = width - left;
        }
        let length = line_length(&line);
        if length < 0.05 || parts.is_empty() || distance(line[0], [0., 0.]) > 0.01 {
            return None;
        }
        let p = sample(&line, 5_f64.min(length / 2.)).0;
        let outer = [left, width - left];
        let mut curb = [f64::NEG_INFINITY; 2];
        let mut markings = Vec::new();
        let mut strips = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            let right = left - part.width;
            if part.kind.carriageway() {
                curb[0] = curb[0].max(left);
                curb[1] = curb[1].max(-right);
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
        if !curb[0].is_finite() {
            curb = outer;
        }
        Some(Self {
            index,
            line,
            angle: p[1].atan2(p[0]),
            trim: 0.,
            limit: length * 0.45,
            outer,
            curb,
            markings,
            strips,
        })
    }

    fn width(&self, outer: bool) -> [f64; 2] {
        if outer { self.outer } else { self.curb }
    }

    fn endpoint(&self, offset: f64) -> ([f64; 2], [f64; 2]) {
        let (p, d) = sample(&self.line, self.trim);
        (beside(p, d, offset), d)
    }
}

/// A cubic with its tangents aligned to the two trimmed roads.
fn curve(a: &End, left: f64, b: &End, right: f64, corner: bool) -> Ring {
    let (p, u) = a.endpoint(left);
    let (q, v) = b.endpoint(right);
    let length = distance(p, q);
    let (first, last) = if corner {
        (0.39 * length, 0.39 * length)
    } else {
        (0.5 * length, 0.15 * length)
    };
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

fn between(mut left: Ring, right: Ring) -> Vec<Polygon> {
    left.extend(right.into_iter().rev());
    left.simplify_shape(FillRule::NonZero)
}

fn through(a: &End, b: &End, outer: bool) -> Vec<Polygon> {
    let [al, ar] = a.width(outer);
    let [bl, br] = b.width(outer);
    between(curve(a, al, b, -br, false), curve(a, -ar, b, bl, false))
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

fn width_step(a: &End, b: &End) -> f64 {
    let left = (a.curb[0] - b.curb[1]).abs();
    let right = (a.curb[1] - b.curb[0]).abs();
    left.max(right)
        .max((a.outer[0] - b.outer[1]).abs())
        .max((a.outer[1] - b.outer[0]).abs())
}
fn taper_length(a: &End, b: &End, bend: f64) -> f64 {
    let half = a.outer.into_iter().chain(b.outer).fold(0., f64::max);
    (width_step(a, b) * 4. + half * bend.tan() + 0.01).min(20.)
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
    let carriageway = through(a, b, false);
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
    let diff = b.markings.len() as isize - a.markings.len() as isize;
    let shift = if let (Some(i), Some(j)) = (center(&a.markings), center(&b.markings)) {
        j - i
    } else if (left - right).abs() < 0.2 {
        diff / 2
    } else if left < right {
        0
    } else {
        diff
    };
    for (i, &(kind, x)) in a.markings.iter().enumerate() {
        if let Some(&(_, y)) = i.checked_add_signed(shift).and_then(|j| b.markings.get(j)) {
            result
                .markings
                .push((kind, frame.line(&curve(a, x, b, y, false))));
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
                let strip = between(curve(a, l, b, y, false), curve(a, r, b, x, false));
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

fn boundary(ends: &[End], outer: bool) -> Vec<Polygon> {
    let mut ring = Vec::new();
    for (i, a) in ends.iter().enumerate() {
        let b = &ends[(i + 1) % ends.len()];
        ring.extend(curve(a, a.width(outer)[0], b, -b.width(outer)[1], true));
    }
    let mut area = ring.simplify_shape(FillRule::NonZero);
    // Opposing arms need a full-width path through the intersection, even
    // when an oblique side road would otherwise pinch its corners.
    for (i, a) in ends.iter().enumerate() {
        for b in &ends[i + 1..] {
            if (gap(a, b) - PI).abs() <= 35_f64.to_radians() {
                area = area.overlay(&through(a, b, outer), OverlayRule::Union, FillRule::NonZero);
            }
        }
    }
    area
}

/// Join arms at their common endpoint. Only commit trims for a single connected
/// carriageway. On closely spaced junctions the corner curves can cross and
/// leave separate pieces of asphalt, in which case the roads keep their ends.
pub fn junction(arms: &[Arm<'_>]) -> Option<Junction> {
    let structure = crate::Structure::shared(arms.iter().map(|arm| &arm.section.structure));
    let mut result = build_junction(arms, structure.kind == crate::StructureKind::Bridge)?;
    result.structure = structure;
    Some(result)
}

fn build_junction(arms: &[Arm<'_>], bridge: bool) -> Option<Junction> {
    let first = arms.first()?;
    let frame = Frame::new(*if first.at_start {
        first.line.first()
    } else {
        first.line.last()
    }?);
    let mut ends = arms
        .iter()
        .enumerate()
        .map(|(i, &arm)| End::new(i, arm, &frame))
        .collect::<Option<Vec<_>>>()?;
    if ends.len() < 2 {
        return None;
    }
    if let [a, b] = ends.as_mut_slice() {
        let bend = (gap(a, b) - PI).abs();
        if bend <= 20_f64.to_radians() {
            let mut j = continuation(a, b, bend, &frame)?;
            if bridge {
                j.edges = vec![
                    frame.line(&curve(a, a.outer[0], b, -b.outer[1], false)),
                    frame.line(&curve(a, -a.outer[1], b, b.outer[0], false)),
                ];
            }
            return Some(j);
        }
    }
    ends.sort_by(|a, b| a.angle.total_cmp(&b.angle));
    for i in 0..ends.len() {
        let j = (i + 1) % ends.len();
        let angle = gap(&ends[i], &ends[j]);
        if angle >= PI || angle < 1e-6 {
            continue;
        }
        let l = ends[i].outer[0];
        let r = ends[j].outer[1];
        // Intersect the two offset rays and leave room for a 5 m curb radius.
        let reach = (5. / (angle / 2.).tan()).min(10.);
        let first = (r + l * angle.cos()) / angle.sin() + reach;
        let second = (l + r * angle.cos()) / angle.sin() + reach;
        ends[i].trim = ends[i].trim.max(first).min(ends[i].limit);
        ends[j].trim = ends[j].trim.max(second).min(ends[j].limit);
    }
    let mut result = if ends.len() >= 3
        && let Some(single) = ends.iter().position(|a| {
            ends.iter()
                .all(|b| a.index == b.index || (gap(a, b) - PI).abs() <= 35_f64.to_radians())
        }) {
        fork(&mut ends, single, &frame, bridge)?
    } else {
        intersection(&ends, &frame, bridge)?
    };
    // Forks can change the trims, and their lane counts need not match for
    // a cycle or bus lane to have one clear continuation across the split.
    connect_strips(&ends, arms, &frame, &mut result);
    Some(result)
}

fn intersection(ends: &[End], frame: &Frame, bridge: bool) -> Option<Junction> {
    let outline = boundary(ends, true);
    let carriageway =
        boundary(ends, false).overlay(&outline, OverlayRule::Intersect, FillRule::NonZero);
    if carriageway.len() != 1 {
        return None;
    }
    let sidewalk = corners(&outline, &carriageway);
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
        ..Junction::default()
    })
}

// Prefer a through movement, then follow an inside corner (cycle strips only; bus
// lanes carry straight on). Offsets are relative to the outward tangent, so the far
// arm must use the opposite side.
fn connect_strips(ends: &[End], arms: &[Arm<'_>], frame: &Frame, result: &mut Junction) {
    use crate::Direction;
    let mut cycles = Vec::new();
    for end in ends {
        for &(kind, left, right) in &end.strips {
            let (PartKind::CycleTrack(dir) | PartKind::CycleLane(dir) | PartKind::Bus(dir)) = kind
            else {
                continue;
            };
            let arm = arms[end.index];
            let outward = if arm.at_start { dir } else { dir.reverse() };
            cycles.push((end, kind, left, right, outward));
        }
    }
    let bus = |kind: PartKind| matches!(kind, PartKind::Bus(_));
    let partner = |i: usize| {
        let (a, kind, l, r, d) = cycles[i];
        let compatible = |b: &End, other: PartKind, x: f64, y: f64, e: Direction| {
            bus(kind) == bus(other)
                && (l + r).is_sign_positive() != (x + y).is_sign_positive()
                && (d == Direction::Both || e == Direction::Both || d != e)
                && arms[a.index].section.structure.level()
                    == arms[b.index].section.structure.level()
        };
        let mut through = None;
        let mut corner = None;
        for (j, &(b, other, x, y, e)) in cycles.iter().enumerate() {
            if !compatible(b, other, x, y, e) {
                continue;
            }
            if (gap(a, b) - PI).abs() <= 35_f64.to_radians() {
                if through.replace((j, false)).is_some() {
                    return None;
                }
                continue;
            }
            // A bus lane only carries straight on: turning traffic shares the corner.
            if bus(kind) {
                continue;
            }
            // Only join strips facing the same curb. Never cut across a
            // third arm or double back between the branches of a fork.
            let (from, to) = if l + r > 0. { (a, b) } else { (b, a) };
            let angle = gap(from, to);
            if (45_f64.to_radians()..145_f64.to_radians()).contains(&angle)
                && !ends
                    .iter()
                    .any(|end| end.index != from.index && gap(from, end) < angle)
            {
                corner = Some((j, true));
            }
        }
        through.or(corner)
    };
    for (i, &(a, kind, l, r, _)) in cycles.iter().enumerate() {
        let Some((j, corner)) = partner(i) else {
            continue;
        };
        if j <= i || partner(j) != Some((i, corner)) {
            continue;
        }
        let (b, _, x, y, _) = cycles[j];
        let left = curve(a, l, b, y, corner);
        let right = curve(a, r, b, x, corner);
        let strip = between(left.clone(), right.clone());
        if strip.len() != 1 {
            continue;
        }
        result.strips.push((kind, world(frame, strip)));
        if bus(kind) {
            continue;
        }
        for edge in [left, right] {
            result
                .markings
                .push((MarkingKind::CycleCrossing, frame.line(&edge)));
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

/// A split or merge has no inside corner between its branches. Join the full
/// incoming width to each branch, keeping only the union of those tapers.
fn fork(ends: &mut [End], single: usize, frame: &Frame, bridge: bool) -> Option<Junction> {
    let a = &ends[single];
    let taper = ends
        .iter()
        .filter(|b| a.index != b.index)
        .map(|b| taper_length(a, b, (gap(a, b) - PI).abs()))
        .fold(0., f64::max);
    let mut trims = vec![0.; ends.len()];
    for e in &mut *ends {
        e.trim = e.trim.max(taper).min(e.limit);
        trims[e.index] = e.trim;
    }
    let a = &ends[single];
    let mut branches = ends
        .iter()
        .filter(|b| a.index != b.index)
        .collect::<Vec<_>>();
    branches.sort_by(|x, y| gap(a, x).total_cmp(&gap(a, y)));
    let area = |outer| {
        branches
            .iter()
            .flat_map(|b| through(a, b, outer))
            .collect::<Vec<_>>()
            .simplify_shape(FillRule::NonZero)
    };
    let outline = area(true);
    let carriageway = area(false).overlay(&outline, OverlayRule::Intersect, FillRule::NonZero);
    if carriageway.len() != 1 {
        return None;
    }
    let sidewalk = corners(&outline, &carriageway);
    let mut result = Junction {
        trims,
        edges: if bridge {
            deck_edges(frame, ends, &outline)
        } else {
            Vec::new()
        },
        carriageway: world(frame, carriageway),
        sidewalk: world(frame, sidewalk),
        ..Junction::default()
    };
    // A pair of adjacent branch curbs consumes one incoming lane boundary.
    let count = branches.iter().map(|b| b.markings.len() + 1).sum::<usize>() - 1;
    if count != a.markings.len() {
        return Some(result);
    }
    let mut source = a.markings.iter();
    for (i, &branch) in branches.iter().enumerate() {
        if i > 0 {
            let prev = branches[i - 1];
            let &(kind, x) = source.next()?;
            let first = curve(a, x, prev, prev.curb[0], false);
            let second = curve(a, x, branch, -branch.curb[1], false);
            split_marking(frame, kind, &first, &second, &mut result.markings);
        }
        for &(kind, y) in branch.markings.iter().rev() {
            let &(_, x) = source.next()?;
            result
                .markings
                .push((kind, frame.line(&curve(a, x, branch, y, false))));
        }
    }
    Some(result)
}

fn split_marking(
    frame: &Frame,
    kind: MarkingKind,
    first: &Ring,
    second: &Ring,
    out: &mut Vec<(MarkingKind, Ring)>,
) {
    let mid = first
        .iter()
        .zip(second)
        .map(|(a, b)| [0, 1].map(|i| f64::midpoint(a[i], b[i])))
        .collect::<Ring>();
    // The shared line opens into two edges over the last third of the fork.
    let split = 2 * (mid.len() - 1) / 3;
    out.push((kind, frame.line(&mid[..=split])));
    for edge in [first, second] {
        let points = (split..mid.len())
            .map(|i| {
                let t = (i - split) as f64 / (mid.len() - 1 - split) as f64;
                let share = t * t * (3. - 2. * t);
                [0, 1].map(|j| mid[i][j] + share * (edge[i][j] - mid[i][j]))
            })
            .collect::<Ring>();
        out.push((MarkingKind::Edge, frame.line(&points)));
    }
}

/// Shrink and regrow sidewalk corners by 15 cm to remove slivers thinner
/// than 30 cm where a sidewalk ends, as in the Java profile.
fn corners(outline: &[Polygon], carriageway: &[Polygon]) -> Vec<Polygon> {
    let sidewalk = outline.overlay(&carriageway, OverlayRule::Difference, FillRule::NonZero);
    let style = |offset| OutlineStyle::new(offset).line_join(LineJoin::Miter(0.2));
    sidewalk.outline(&style(-0.15)).outline(&style(0.15))
}
