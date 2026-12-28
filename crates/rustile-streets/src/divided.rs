//! At a fork the two mapped axes converge on one OSM node.
//! Keep each carriageway on its own side until the mapped axes are far enough apart.
use crate::{
    Direction::{Backward, Forward},
    Frame, RoadClass, RoadSegment,
    markings::{beside, distance, project, sample},
    network::Ends,
};
use rustile_core::WorldPoint;
use rustile_geom::{Ring, line_length};
use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};

/// The original bearings determine the order of the arms even when the new lines
/// start parallel. The node stays on the undivided road.
pub(super) struct Split {
    pub origin: WorldPoint,
    pub angles: [f64; 3],
    pub straight: f64,
    /// Inner boundary in local metres until the two one-way roads part.
    pub seam: Ring,
}

type End = (usize, usize);

#[derive(Clone, Copy)]
enum Transition<'a> {
    Median(&'a BTreeMap<usize, Ring>),
    Paired,
    Connected,
}

impl<'a> Transition<'a> {
    /// A median can close again at the far end of this segment or the next
    /// one. Keep that fit even when a short tag split separates the two ends.
    fn axis(self, index: usize, original: &'a [WorldPoint]) -> &'a [WorldPoint] {
        match self {
            Self::Median(lines) => lines.get(&index).map_or(original, Vec::as_slice),
            Self::Paired | Self::Connected => original,
        }
    }
}

struct Branch {
    index: usize,
    end: usize,
    axis: Ring,
    half: f64,
    next: Option<(End, f64)>,
    side: Option<End>,
}

impl Branch {
    fn new(
        (index, end): End,
        road: RoadSegment<'_>,
        transition: Transition<'_>,
        frame: &Frame,
    ) -> Self {
        let mut axis = transition
            .axis(index, road.line)
            .iter()
            .map(|&p| frame.local(p))
            .collect::<Ring>();
        if end == 1 {
            axis.reverse();
        }
        Self {
            index,
            end,
            axis,
            half: half_width(road),
            next: None,
            side: None,
        }
    }

    /// Look through a short tag split, and for paired forks also past a single
    /// narrow access. Both pieces must carry the same lanes in the same direction.
    fn extend(
        &mut self,
        segments: &[RoadSegment<'_>],
        ends: &Ends,
        frame: &Frame,
        transition: Transition<'_>,
    ) {
        let length = line_length(&self.axis);
        if length >= 40. {
            return;
        }
        let road = segments[self.index];
        let node = road.nodes[1 - self.end];
        let Some(arms) = ends.get(&node) else {
            return;
        };
        let mut others = arms.iter().copied().filter(|a| a.0 != self.index);
        let Some(mut other) = others.next() else {
            return;
        };
        if let Some(mut side) = others.next() {
            if !matches!(transition, Transition::Paired) || arms.len() != 3 || self.half < 2.5 {
                return;
            }
            if half_width(segments[other.0]) < half_width(segments[side.0]) {
                std::mem::swap(&mut side, &mut other);
            }
            let access = segments[side.0];
            if half_width(access) > 2.
                || access.section.placed
                || access.section.structure.level() != road.section.structure.level()
            {
                return;
            }
            self.side = Some(side);
        }
        let (index, at) = other;
        let next = segments[index];
        let Some(dir) = road.section.oneway() else {
            return;
        };
        let expected = if self.end == at { dir } else { dir.reverse() };
        if index == self.index
            || next.section.placed
            || next.section.oneway() != Some(expected)
            || next.section.class != road.section.class
            || next.section.structure.level() != road.section.structure.level()
            || next.section.lanes(expected) != road.section.lanes(dir)
            || (half_width(next) - self.half).abs() > 0.01
            || ((road.bearing(1 - self.end) - next.bearing(at)).rem_euclid(TAU) - PI).abs()
                > 35_f64.to_radians()
        {
            return;
        }
        let points = transition
            .axis(index, next.line)
            .iter()
            .map(|&p| frame.local(p));
        if at == 0 {
            self.axis.extend(points.skip(1));
        } else {
            self.axis.extend(points.rev().skip(1));
        }
        self.next = Some(((index, at), length));
    }

    /// Keep the original segment ids and give both pieces the same new endpoint.
    fn store(
        &self,
        frame: &Frame,
        line: Ring,
        lines: &mut Vec<(usize, Ring)>,
        segments: &[RoadSegment<'_>],
    ) {
        let mut push = |(index, at): End, mut points: Ring| {
            if at == 1 {
                points.reverse();
            }
            lines.push((index, frame.line(&points)));
        };
        if let Some((next, distance)) = self.next {
            let length = line_length(&line);
            let cut = distance.min(length * 0.95);
            push(
                (self.index, self.end),
                crate::junction::stretch(&line, 0., cut),
            );
            push(next, crate::junction::stretch(&line, cut, length));
            if let Some((index, end)) = self.side {
                // All arms must still share a node after moving the carriageway.
                let mut side = segments[index].line.to_vec();
                let at = if end == 0 { 0 } else { side.len() - 1 };
                side[at] = frame.world(sample(&line, cut).0);
                lines.push((index, side));
            }
        } else {
            push((self.index, self.end), line);
        }
    }

    /// Start on the trunk tangent and ease back onto the mapped axis. Keep the
    /// far end untouched so the next junction retains its approach direction.
    fn aligned(
        &mut self,
        along: [f64; 2],
        offset: f64,
        straight: f64,
        finish: f64,
        connected: bool,
    ) -> Option<(Ring, usize)> {
        if let Some((_, length)) = self.next
            && finish <= length
        {
            self.axis = crate::junction::stretch(&self.axis, 0., length);
            self.next = None;
        }
        let start = beside(along.map(|v| straight * v), along, offset);
        let (target, tangent) = sample(&self.axis, finish);
        let run = (target[0] - start[0]) * along[0] + (target[1] - start[1]) * along[1];
        let forward = tangent[0] * along[0] + tangent[1] * along[1];
        if run < 1. || forward < if connected { 0.25 } else { 0.5 } {
            return None;
        }
        // Do not pull a branch back across the divider to match a steep tangent.
        let lateral = |p: [f64; 2]| along[0] * p[1] - along[1] * p[0];
        let step = (lateral(target) - offset).abs();
        let slope = lateral(tangent).abs();
        let handle = if connected {
            0.35
        } else if slope > 1e-6 {
            (step / (slope * distance(start, target))).clamp(0.18, 0.35)
        } else {
            0.35
        };
        let mut line = vec![beside([0., 0.], along, offset)];
        line.extend(crate::junction::bezier(
            (start, along.map(|v| -v)),
            (target, tangent),
            0.35,
            handle,
        ));
        let bend = line.len();
        line.extend(
            crate::junction::stretch(&self.axis, finish, line_length(&self.axis))
                .into_iter()
                .skip(1),
        );
        Some((line, bend))
    }
}

/// Two independently tangent curves can still overlap on the inside of a bend.
/// Share the correction equally, measuring perpendicular to the other axis.
/// Only the sampled curves move. The first stretch and the mapped tails stay put.
fn separate(a: &mut [[f64; 2]], b: &mut [[f64; 2]], width: f64) -> Option<()> {
    let corrected = |line: &[[f64; 2]], other: &[[f64; 2]]| -> Option<Ring> {
        line.iter()
            .skip(2)
            .map(|&p| {
                let (d, s) = project(other, p);
                if d >= width {
                    return Some(p);
                }
                if d < width * 0.5 {
                    return None;
                }
                let q = sample(other, s).0;
                Some([0, 1].map(|i| p[i] + (p[i] - q[i]) * (width - d) / (2. * d)))
            })
            .collect()
    };
    // A second pass accounts for the change in tangent on the first pass.
    for _ in 0..2 {
        let l = corrected(a, b)?;
        let r = corrected(b, a)?;
        a[2..].copy_from_slice(&l);
        b[2..].copy_from_slice(&r);
    }
    Some(())
}

fn half_width(segment: RoadSegment<'_>) -> f64 {
    segment
        .section
        .parts
        .iter()
        .filter(|p| p.kind.travel())
        .map(|p| p.width)
        .sum::<f64>()
        / 2.
}

/// Only driving lanes can run side by side. A sidewalk, parking or shoulder on
/// the inner edge needs the median from the start, or it lands on the other
/// carriageway. `left` is the branch on the left, looking from the trunk.
fn open_inside(section: &crate::CrossSection, at: usize, left: bool) -> bool {
    let inner = if left == (at == 0) {
        section.parts.last()
    } else {
        section.parts.first()
    };
    inner.is_some_and(|p| p.kind.travel())
}

/// Offset of the opposing-traffic divider, including any shift for a turn pocket.
fn divider(main: &crate::CrossSection, end: usize) -> f64 {
    let before = main
        .parts
        .iter()
        .take_while(|p| p.kind.traffic() != Some(Forward))
        .map(|p| p.width)
        .sum::<f64>();
    (main.line_offset - before) * if end == 0 { -1. } else { 1. }
}

/// Two complementary one-way arms and one undivided road on the same level.
fn trunk_index(sections: [&crate::CrossSection; 3]) -> Option<usize> {
    let mut trunks = sections
        .iter()
        .enumerate()
        .filter(|(_, s)| s.oneway().is_none());
    let (trunk, main) = trunks.next()?;
    if trunks.next().is_some()
        || sections.iter().any(|s| {
            s.class == RoadClass::Link
                || s.placed
                || s.structure.level() != main.structure.level()
                || s.parts.iter().any(|p| p.kind == crate::PartKind::Turn)
        })
    {
        return None;
    }
    Some(trunk)
}

/// The approach direction and the order of the arms are fixed before any
/// branch is moved. All distances in this frame are local metres.
struct Fork {
    frame: Frame,
    angles: [f64; 3],
    trunk: usize,
}

impl Fork {
    fn new(segments: &[RoadSegment<'_>], ends: [End; 3], trunk: usize) -> Self {
        let (index, end) = ends[trunk];
        let line = segments[index].line;
        let origin = line[if end == 0 { 0 } else { line.len() - 1 }];
        Self {
            frame: Frame::new(origin),
            angles: ends.map(|(i, at)| segments[i].bearing(at)),
            trunk,
        }
    }

    fn turn(&self, i: usize) -> f64 {
        (self.angles[i] - self.angles[self.trunk]).rem_euclid(TAU) - PI
    }
}

/// Geometry in metres looking from the two-way road towards the median.
fn divide(
    segments: &[RoadSegment<'_>],
    network: &Ends,
    lines: &BTreeMap<usize, Ring>,
    ends: [End; 3],
) -> Option<(Split, Vec<(usize, Ring)>)> {
    let sections = ends.map(|(i, _)| segments[i].section);
    let trunk = trunk_index(sections)?;
    let main = sections[trunk];
    let fork = Fork::new(segments, ends, trunk);
    let (_, end) = ends[trunk];
    // Left-hand carriageway arrives, right-hand carriageway leaves (right-hand traffic).
    let mut branches = [None, None];
    for i in 0..3 {
        if i == trunk {
            continue;
        }
        let (index, at) = ends[i];
        let section = sections[i];
        let traffic = section.oneway()?;
        let outgoing = (at == 0) == (traffic == Forward);
        let direction = if outgoing == (end == 1) {
            Forward
        } else {
            Backward
        };
        let turn = fork.turn(i);
        if main.lanes(direction) != section.lanes(traffic)
            || turn.abs() > 35_f64.to_radians()
            || outgoing == (turn > 0.) && turn.abs() > 5_f64.to_radians()
            || !open_inside(section, at, !outgoing)
        {
            return None;
        }
        branches[usize::from(outgoing)] = Some(Branch::new(
            ends[i],
            segments[index],
            Transition::Median(lines),
            &fork.frame,
        ));
    }
    fit(
        segments,
        network,
        &fork,
        branches,
        divider(main, end),
        Transition::Median(lines),
    )
}

fn fit(
    segments: &[RoadSegment<'_>],
    network: &Ends,
    fork: &Fork,
    branches: [Option<Branch>; 2],
    divider: f64,
    transition: Transition<'_>,
) -> Option<(Split, Vec<(usize, Ring)>)> {
    let [Some(mut left), Some(mut right)] = branches else {
        return None;
    };
    let forward = fork.angles[fork.trunk] + PI;
    let along = [forward.cos(), forward.sin()];
    left.extend(segments, network, &fork.frame, transition);
    right.extend(segments, network, &fork.frame, transition);

    let lateral = |p: [f64; 2]| along[0] * p[1] - along[1] * p[0];
    let reach = [&left, &right]
        .into_iter()
        .map(|branch| {
            let far = segments[branch.index].nodes[1 - branch.end];
            // Reserve half the road if the same two branches meet a second trunk.
            let both = network.get(&far).is_some_and(|arms| {
                arms.iter().any(|a| a.0 == left.index) && arms.iter().any(|a| a.0 == right.index)
            });
            line_length(&branch.axis) * if both { 0.45 } else { 0.75 }
        })
        .fold(60., f64::min);
    let clear = (1..=reach as u32).map(f64::from).find(|&s| {
        lateral(sample(&left.axis, s).0) - lateral(sample(&right.axis, s).0)
            >= left.half + right.half
    })?;
    // Keep a straight approach for the divider, then ease the axes apart
    // over roughly the distance it took the mapped ways to clear one another.
    // A mapped exit may bend sharply just past the split. Join it
    // beyond the bend to avoid a second turn back towards the ring.
    let connected = matches!(transition, Transition::Connected);
    let finish = (clear * if connected { 1.5 } else { 1.25 }).min(reach);
    let straight = clear * if connected { 0.25 } else { 0.4 };
    let mut lines = Vec::new();
    let (mut a, n) = left.aligned(along, divider + left.half, straight, finish, connected)?;
    let (mut b, m) = right.aligned(along, divider - right.half, straight, finish, connected)?;
    let seam = if matches!(transition, Transition::Paired | Transition::Connected) {
        separate(&mut a[..n], &mut b[..m], left.half + right.half)?;
        // A short access can cut a branch before the two carriageways part.
        // Follow their common edge across that cut, stopping at the first gap.
        let l = crate::offset::parallel(&a[..n], -left.half);
        let r = crate::offset::parallel(&b[..m], right.half);
        (0..=finish as u32)
            .map(f64::from)
            .map(|s| (sample(&l, s).0, sample(&r, s).0))
            .take_while(|&(p, q)| lateral(p) - lateral(q) < 0.1)
            .map(|(p, q)| [0, 1].map(|i| f64::midpoint(p[i], q[i])))
            .collect()
    } else {
        Vec::new()
    };
    left.store(&fork.frame, a, &mut lines, segments);
    right.store(&fork.frame, b, &mut lines, segments);
    Some((
        Split {
            origin: fork.frame.origin,
            angles: fork.angles,
            straight,
            seam,
        },
        lines,
    ))
}

/// Where a short one-way road connects a merge to a split, the four branches
/// share one lane grid. Fit both ends or neither so a failed fit cannot displace
/// half the junction. The outer arms may be stored in either OSM direction.
fn fork_end(
    segments: &[RoadSegment<'_>],
    network: &Ends,
    index: usize,
    end: usize,
    transition: Transition<'_>,
    groups: Option<&crate::connectivity::Groups>,
) -> Option<(Split, Vec<(usize, Ring)>)> {
    let road = segments[index];
    let arms: [End; 3] = network.get(&road.nodes[end])?.as_slice().try_into().ok()?;
    let trunk = arms.iter().position(|a| *a == (index, end))?;
    let main = road.section;
    let traffic = main.oneway()?;
    let leaves = (end == 0) == (traffic == Forward);
    let fork = Fork::new(segments, arms, trunk);
    let mut order = [(trunk + 1) % 3, (trunk + 2) % 3];
    order.sort_by(|&a, &b| fork.turn(a).total_cmp(&fork.turn(b)));
    let mut branches = [None, None];
    let mut count = 0;
    let mut right = 0;
    for (side, i) in order.into_iter().enumerate() {
        let (id, at) = arms[i];
        let branch = segments[id];
        let section = branch.section;
        let dir = section.oneway()?;
        if ((at == 0) == (dir == Forward)) == leaves
            || fork.turn(i).abs() > 35_f64.to_radians()
            || section.placed
            || !open_inside(section, at, side == 1)
            || section.class != RoadClass::Other
            || section.structure.level() != main.structure.level()
            || section
                .parts
                .iter()
                .any(|p| p.kind == crate::PartKind::Turn)
        {
            return None;
        }
        count += section.lanes(dir);
        if side == 0 {
            right = count;
        }
        branches[1 - side] = Some(Branch::new(arms[i], branch, transition, &fork.frame));
    }
    if count != main.lanes(traffic) {
        return None;
    }
    // Relations are in driver order. Reject a crossing or shared assignment
    // instead of moving a complete carriageway over the opposite branch.
    if let Some(g) = groups
        && (g.trunk != trunk || g.starts[order[0]] != 0 || g.starts[order[1]] != right)
    {
        return None;
    }
    let before = if end == 0 { right } else { count - right };
    let left = main.line_offset
        - main
            .parts
            .iter()
            .take_while(|p| !p.kind.travel())
            .map(|p| p.width)
            .sum::<f64>();
    let boundary = left
        - main
            .parts
            .iter()
            .filter(|p| p.kind.travel())
            .take(before)
            .map(|p| p.width)
            .sum::<f64>();
    let offset = if end == 0 { -boundary } else { boundary };
    fit(segments, network, &fork, branches, offset, transition)
}

pub(super) fn pair_forks(
    segments: &[RoadSegment<'_>],
    network: &Ends,
    groups: &BTreeMap<i64, crate::connectivity::Groups>,
    splits: &mut BTreeMap<i64, Split>,
    lines: &mut BTreeMap<usize, Ring>,
) {
    for (index, road) in segments.iter().enumerate() {
        let main = road.section;
        if main.placed
            || main.class != RoadClass::Other
            || main.parts.len() < 3
            || road.nodes[0] == road.nodes[1]
            || !road.nodes.iter().all(|n| {
                network.get(n).is_some_and(|arms| arms.len() == 3) && !splits.contains_key(n)
            })
            || main.oneway().is_none_or(|d| main.lanes(d) < 3)
            || main.parts.iter().any(|p| p.kind == crate::PartKind::Turn)
        {
            continue;
        }
        let frame = Frame::new(road.line[0]);
        let length = line_length(&road.line.iter().map(|&p| frame.local(p)).collect::<Ring>());
        if !(1.0..=40.).contains(&length) {
            continue;
        }
        let [a, b] = road.nodes;
        let [Some((start, first)), Some((end, last))] = [0, 1].map(|at| {
            fork_end(
                segments,
                network,
                index,
                at,
                Transition::Paired,
                groups.get(&road.nodes[at]),
            )
        }) else {
            continue;
        };
        if lines.contains_key(&index)
            || first
                .iter()
                .chain(&last)
                .any(|(i, _)| lines.contains_key(i))
            || first.iter().any(|(i, _)| last.iter().any(|(j, _)| i == j))
        {
            continue;
        }
        lines.extend(first);
        lines.extend(last);
        splits.insert(a, start);
        splits.insert(b, end);
    }
    // Complete direct connections also establish the lane boundary at
    // an isolated fork. Give already fitted medians and pairs priority.
    for (&node, group) in groups {
        let (index, end) = network[&node][group.trunk];
        let main = segments[index].section;
        if group.fan.is_some()
            || splits.contains_key(&node)
            || lines.contains_key(&index)
            || main.placed
            || main.class != RoadClass::Other
        {
            continue;
        }
        if let Some((split, moved)) = fork_end(
            segments,
            network,
            index,
            end,
            Transition::Connected,
            Some(group),
        ) && moved.iter().all(|(i, _)| !lines.contains_key(i))
        {
            lines.extend(moved);
            splits.insert(node, split);
        }
    }
}

pub(super) fn align(
    segments: &[RoadSegment<'_>],
    ends: &Ends,
) -> (BTreeMap<i64, Split>, BTreeMap<usize, Ring>) {
    let mut splits = BTreeMap::new();
    let mut lines = BTreeMap::new();
    for (&node, arms) in ends {
        if let &[a, b, c] = arms.as_slice()
            && let Some((split, adjusted)) = divide(segments, ends, &lines, [a, b, c])
        {
            splits.insert(node, split);
            lines.extend(adjusted);
        }
    }
    (splits, lines)
}
