//! Lanes that come and go: acceleration and deceleration lanes at motorway slip roads, and
//! turn lanes that open beside a road that otherwise carries straight on.

use crate::{
    CrossSection, Direction, Frame, RoadClass, StructureKind,
    junction::stretch,
    markings::{project, sample},
};
use rustile_core::WorldPoint;
use rustile_geom::{Ring, line_length};
use std::{
    collections::BTreeMap,
    f64::consts::{PI, TAU},
};

/// A road segment that owns its geometry, before the network is built.
#[derive(Debug, Clone)]
pub struct Road {
    /// The way and segment it comes from. Pieces of one segment share it.
    pub source: u64,
    pub nodes: [i64; 2],
    pub line: Ring,
    pub section: CrossSection,
}

/// Length of an entry or exit lane without its taper, in metres. Real ones vary; OSM only
/// tells when a mapper drew the lane.
const SLIP_LANE: f64 = 150.;
/// Synthetic nodes between the pieces of a split road. OSM ids stay far below.
const SPLIT_NODE: i64 = 1 << 62;

impl CrossSection {
    /// The one direction traffic takes on a carriageway, or none on a two-way road.
    pub(super) fn oneway(&self) -> Option<Direction> {
        let mut directions = self.parts.iter().filter_map(|p| p.kind.traffic());
        let first = directions.next().filter(|&d| d != Direction::Both)?;
        directions.all(|d| d == first).then_some(first)
    }

    pub(super) fn lanes(&self, direction: Direction) -> usize {
        self.parts
            .iter()
            .filter(|p| p.kind.traffic() == Some(direction))
            .count()
    }

    /// Add a travel lane outside the outermost one, on the left or right of the way. The
    /// other lanes stay where they are.
    fn widened(&self, left: bool) -> Self {
        let mut result = self.clone();
        let mut travel = (0..self.parts.len()).filter(|&i| self.parts[i].kind.travel());
        let edge = if left {
            travel.next()
        } else {
            travel.next_back()
        };
        let Some(edge) = edge else { return result };
        let lane = self.parts[edge];
        result
            .parts
            .insert(if left { edge } else { edge + 1 }, lane);
        result
            .turns
            .insert(if left { edge } else { edge + 1 }, None);
        if left {
            result.line_offset += lane.width;
        }
        result
    }

    /// Outer lanes that only turn off or end, on the left and right of the way: their
    /// number and width. A lane that turns across oncoming traffic does not count, as the
    /// road usually widens to both sides for it.
    fn pockets(&self) -> [(usize, f64); 2] {
        const RIGHT: [&str; 4] = ["right", "slight_right", "sharp_right", "merge_to_left"];
        const LEFT: [&str; 4] = ["left", "slight_left", "sharp_left", "merge_to_right"];
        let mut result = [(0, 0.); 2];
        if self.placed {
            return result;
        }
        let only = |turn: &Option<String>, allowed: &[&str]| {
            turn.as_deref()
                .is_some_and(|t| t.split(';').all(|v| allowed.contains(&v.trim())))
        };
        let oneway = self.oneway();
        for direction in [Direction::Forward, Direction::Backward] {
            // Lanes from left to right as the driver sees them.
            let mut lanes = self
                .parts
                .iter()
                .zip(&self.turns)
                .filter(|(p, _)| p.kind.traffic() == Some(direction))
                .map(|(p, turn)| (p.width, turn))
                .collect::<Vec<_>>();
            if direction == Direction::Backward {
                lanes.reverse();
            }
            let right = lanes.iter().rev().take_while(|l| only(l.1, &RIGHT));
            let right = right.fold((0, 0.), |(n, w), l| (n + 1, w + l.0));
            let left = if oneway.is_some() {
                let left = lanes.iter().take_while(|l| only(l.1, &LEFT));
                left.fold((0, 0.), |(n, w), l| (n + 1, w + l.0))
            } else {
                (0, 0.)
            };
            // Without a lane that carries on there is nothing to line up.
            if left.0 + right.0 >= lanes.len() {
                continue;
            }
            let forward = direction == Direction::Forward;
            for (pocket, on_right) in [(left, false), (right, true)] {
                if pocket.0 > 0 {
                    result[usize::from(on_right == forward)] = pocket;
                }
            }
        }
        result
    }

    /// Whether [`pocket_shifts`] can move this road.
    pub fn has_pockets(&self) -> bool {
        self.pockets().iter().any(|p| p.0 > 0)
            || (self.class == RoadClass::Fast && !self.placed && self.parts.len() > 2)
    }

    /// A private entrance can split a turn pocket on the map while being
    /// absent from the routing graph. A merge lane may end at the entrance.
    pub fn continues_turn_pocket(&self, other: &Self) -> bool {
        self.oneway().is_some()
            && self.turns == other.turns
            && !self.turns.iter().flatten().any(|t| t.contains("merge_to_"))
            && same_pocket(self, other, false)
    }

    /// Move the road sideways by a shift from [`pocket_shifts`].
    pub fn shift(&mut self, metres: f64) {
        self.line_offset += metres;
    }
}

/// Direction away from an end, over the first metres.
fn bearing(line: &[WorldPoint], end: usize) -> f64 {
    let frame = Frame::new(line[if end == 0 { 0 } else { line.len() - 1 }]);
    let mut line = line.iter().map(|&p| frame.local(p)).collect::<Ring>();
    if end == 1 {
        line.reverse();
    }
    let p = sample(&line, 5_f64.min(line_length(&line) / 2.)).0;
    p[1].atan2(p[0])
}

fn straight(a: f64, b: f64) -> bool {
    ((a - b).rem_euclid(TAU) - PI).abs() <= 35_f64.to_radians()
}

/// One arm of a node for [`pocket_shifts`]: an id to report, its line and cross-section,
/// and which end (0 or 1) is at the node.
pub type PocketArm<'a> = (i64, &'a [WorldPoint], &'a CrossSection, usize);

/// A change of way id inside a turn pocket does not end the pocket. Compare in
/// travel order, including widths in metres, even if the second way was drawn backwards.
fn same_pocket(a: &CrossSection, b: &CrossSection, reversed: bool) -> bool {
    let pockets = a.pockets();
    let mut next = b.pockets();
    if reversed {
        next.reverse();
    }
    if !pockets.iter().any(|p| p.0 > 0) || pockets != next || a.class != b.class {
        return false;
    }
    let first = a
        .parts
        .iter()
        .filter(|p| p.kind.travel())
        .map(|p| (p.kind.traffic(), p.width));
    let second = b
        .parts
        .iter()
        .filter(|p| p.kind.travel())
        .map(|p| (p.kind.traffic(), p.width));
    if reversed {
        first.eq(second.rev().map(|(d, w)| (d.map(Direction::reverse), w)))
    } else {
        first.eq(second)
    }
}

/// Evidence from both ends of a turn pocket, gathered in any junction order.
/// Only ways with a shift, a veto or a matching neighbour need to be kept.
#[derive(Debug, Default)]
pub struct PocketShifts {
    offsets: BTreeMap<i64, f64>,
    links: BTreeMap<i64, Vec<(i64, f64)>>,
}

impl PocketShifts {
    pub fn observe(&mut self, arms: &[PocketArm<'_>]) {
        if let &[(a, first, left, i), (b, second, right, j)] = arms
            && a != b
            && same_pocket(left, right, i == j)
            && straight(bearing(first, i), bearing(second, j))
        {
            let sign = if i == j { -1. } else { 1. };
            self.links.entry(a).or_default().push((b, sign));
            self.links.entry(b).or_default().push((a, sign));
            return;
        }
        for (way, shift) in pocket_shifts(arms) {
            let kept = self.offsets.entry(way).or_insert(shift);
            if *kept != 0. && (shift == 0. || (shift.abs(), shift) > (kept.abs(), *kept)) {
                *kept = shift;
            }
        }
    }

    /// Resolve each connected group once. An incompatible end pins the whole group.
    pub fn resolve(mut self) -> BTreeMap<i64, f64> {
        while let Some(&first) = self.links.keys().next() {
            let mut group = BTreeMap::<i64, f64>::new();
            let mut stack = vec![(first, 1_f64)];
            let mut offset: Option<f64> = None;
            while let Some((way, sign)) = stack.pop() {
                if let Some(&known) = group.get(&way) {
                    if known.is_sign_negative() != sign.is_sign_negative() {
                        offset = Some(0.);
                    }
                    continue;
                }
                group.insert(way, sign);
                if let Some(&shift) = self.offsets.get(&way) {
                    let value = sign * shift;
                    offset = Some(if offset.is_some_and(|s| !s.total_cmp(&value).is_eq()) {
                        0.
                    } else {
                        value
                    });
                }
                if let Some(neighbors) = self.links.remove(&way) {
                    stack.extend(neighbors.into_iter().map(|(id, dir)| (id, sign * dir)));
                }
            }
            for (way, sign) in group {
                self.offsets.insert(way, sign * offset.unwrap_or_default());
            }
        }
        self.offsets.retain(|_, v| *v != 0.);
        self.offsets
    }
}

/// A wider one-way road fed by two whole carriageways already has all its lanes.
/// Turn arrows at its other end do not mean those lanes open beside the first road.
/// A single lane that joins from a side street does open beside the through lanes.
fn supplied_by_merge(arms: &[PocketArm<'_>], i: usize, angle: f64) -> bool {
    let (_, _, section, end) = arms[i];
    let incoming = |j: usize| {
        let (_, line, other, at) = arms[j];
        let dir = other.oneway()?;
        ((at == 1) == (dir == Direction::Forward)
            && other.class == RoadClass::Other
            && straight(angle, bearing(line, at)))
        .then(|| other.lanes(dir))
    };
    arms.len() == 3
        && section.class == RoadClass::Other
        && section.oneway().is_some_and(|dir| {
            (end == 0) == (dir == Direction::Forward)
                && incoming((i + 1) % 3)
                    .zip(incoming((i + 2) % 3))
                    .is_some_and(|(a, b)| a.min(b) > 1 && a + b == section.lanes(dir))
        })
}

/// How far to move roads with turn pockets so the lanes that carry on line up at this
/// node, as `(id, metres to add to the line offset)`. Zero means that the road must stay:
/// its neighbour here has just as many lanes, so moving it would make them all jump.
///
/// Mappers draw a road as one straight line and only raise its lane count where a turn
/// lane opens. Centring the wider road on that line would make the through lanes swerve,
/// while on the ground they run on and the new lane lies beside them. The road ahead or
/// behind shows it: it has all of this road's lanes but the pocket.
pub fn pocket_shifts(arms: &[PocketArm<'_>]) -> Vec<(i64, f64)> {
    let mut result = Vec::new();
    for (i, &(id, line, section, end)) in arms.iter().enumerate() {
        if !section.has_pockets() {
            continue;
        }
        let pockets = section.pockets();
        let angle = bearing(line, end);
        let next = arms
            .iter()
            .enumerate()
            .filter(|&(j, a)| i != j && a.2.class != RoadClass::Link && !a.2.is_path())
            .map(|(_, a)| (a, bearing(a.1, a.3)))
            .filter(|&(_, b)| straight(angle, b))
            .min_by(|a, b| {
                let off = |b: f64| ((angle - b).rem_euclid(TAU) - PI).abs();
                off(a.1).total_cmp(&off(b.1))
            });
        let Some((&(other, _, next, at), _)) = next else {
            continue;
        };
        if other == id {
            continue;
        }
        // Lanes along and against the way, counted in this way's direction.
        let turned = at == end;
        let ahead = |d: Direction| next.lanes(if turned { d.reverse() } else { d });
        let same = section
            .parts
            .iter()
            .filter_map(|p| p.kind.traffic())
            .all(|d| ahead(d) == section.lanes(d));
        if same || supplied_by_merge(arms, i, angle) {
            result.push((id, 0.));
            continue;
        }
        let mut shift = 0.;
        for (side, &(count, width)) in pockets.iter().enumerate().filter(|(_, p)| p.0 > 0) {
            let own = section.oneway().unwrap_or(if side == 1 {
                Direction::Forward
            } else {
                Direction::Backward
            });
            if ahead(own) + count == section.lanes(own)
                || ahead(own) + pockets[0].0 + pockets[1].0 == section.lanes(own)
            {
                shift += if side == 0 { width / 2. } else { -width / 2. };
            }
        }
        // A motorway lane that starts or ends at a slip road is on the outside: right where
        // traffic keeps right. The slip road shows the side.
        if shift == 0.
            && let Some(own) = section
                .oneway()
                .filter(|_| section.class == RoadClass::Fast && next.class == RoadClass::Fast)
            && ahead(own) + 1 == section.lanes(own)
            && let Some(link) = arms.iter().find(|a| a.2.class == RoadClass::Link)
            && let Some(lane) = section.parts.iter().find(|p| p.kind.travel())
        {
            let turn = (bearing(link.1, link.3) - angle).rem_euclid(TAU) - PI;
            let left = (turn < 0.) == (end == 0);
            shift = if left {
                lane.width / 2.
            } else {
                -lane.width / 2.
            };
        }
        if shift != 0. {
            result.push((id, shift));
        }
    }
    result
}

/// A slip road that joins or leaves a motorway: the motorway's segment before or after it
/// that carries the extra lane, the other one, and the slip road, each with its end at the
/// shared node.
struct Slip {
    lane: (usize, usize),
    through: (usize, usize),
    link: (usize, usize),
    /// The slip road is on the left of the segment with the lane, seen along the way.
    left: bool,
    /// The lane is on the map already.
    mapped: bool,
}

fn slip(roads: &[Road], arms: &[(usize, usize)]) -> Option<Slip> {
    if arms.len() != 3 {
        return None;
    }
    let link = *arms
        .iter()
        .find(|&&(i, _)| roads[i].section.class == RoadClass::Link)?;
    // Traffic on an entry arrives at the node, on an exit it leaves it.
    let arrives = |(i, end): (usize, usize)| {
        let along = roads[i].section.oneway()?;
        Some((end == 1) == (along == Direction::Forward))
    };
    let entry = arrives(link)?;
    let mut lane = None;
    let mut through = None;
    for &arm in arms.iter().filter(|&&a| a != link) {
        if roads[arm.0].section.class != RoadClass::Fast {
            return None;
        }
        if arrives(arm)? == entry {
            through = Some(arm);
        } else {
            lane = Some(arm);
        }
    }
    let (lane, through) = (lane?, through?);
    let angle = |(i, end): (usize, usize)| bearing(&roads[i].line, end);
    let count = |(i, _): (usize, usize)| {
        let section = &roads[i].section;
        section.oneway().map_or(0, |d| section.lanes(d))
    };
    if !straight(angle(lane), angle(through)) {
        return None;
    }
    let mapped = match count(lane).checked_sub(count(through))? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let turn = (angle(link) - angle(lane)).rem_euclid(TAU) - PI;
    Some(Slip {
        lane,
        through,
        link,
        left: (turn < 0.) == (lane.1 == 0),
        mapped,
    })
}

/// How far from the node the slip road runs beside the motorway, not in its lanes. Mappers
/// lead it all the way to the motorway's centre line.
fn alongside(roads: &[Road], slip: &Slip) -> Option<f64> {
    let (road, end) = slip.through;
    let frame = Frame::new(*if end == 0 {
        roads[road].line.first()
    } else {
        roads[road].line.last()
    }?);
    let away = |(i, end): (usize, usize)| {
        let mut line = roads[i]
            .line
            .iter()
            .map(|&p| frame.local(p))
            .collect::<Ring>();
        if end == 1 {
            line.reverse();
        }
        line
    };
    let (main, link) = (away(slip.through), away(slip.link));
    // The same side of the road whichever way its line runs.
    let left = slip.left == (roads[slip.lane.0].section.oneway() == roads[road].section.oneway());
    let section = &roads[road].section;
    let mut offset = section.line_offset;
    let mut target = 0_f64;
    for part in &section.parts {
        if part.kind.travel() {
            let (outside, half) = if left {
                (offset, part.width / 2.)
            } else {
                (part.width - offset, part.width / 2.)
            };
            target = target.max(outside + half);
        }
        offset -= part.width;
    }
    let steps = (line_length(&link).min(2. * SLIP_LANE) / 2.) as u32;
    (0..=steps)
        .map(|i| f64::from(i) * 2.)
        .map(|s| project(&main, sample(&link, s).0))
        .find(|&(off, _)| off >= target)
        .map(|(_, along)| along)
}

/// Draw the lane a motorway gives to entering and leaving traffic where the map only has
/// the slip road's node. The motorway is split where the lane ends, so it closes with the
/// usual taper.
pub fn add_slip_lanes(roads: &mut Vec<Road>) {
    if !roads.iter().any(|r| r.section.class == RoadClass::Fast) {
        return;
    }
    let mut ends = BTreeMap::<i64, Vec<(usize, usize)>>::new();
    for (i, road) in roads.iter().enumerate() {
        for (end, &node) in road.nodes.iter().enumerate() {
            ends.entry(node).or_default().push((i, end));
        }
    }
    // For each segment, the side and length of an extra lane at its start and end.
    let mut plans = BTreeMap::<usize, [Option<(bool, f64)>; 2]>::new();
    for arms in ends.values() {
        let Some(slip) = slip(roads, arms) else {
            continue;
        };
        let turned = roads[slip.lane.0].section.oneway() != roads[slip.through.0].section.oneway();
        if !slip.mapped {
            plans.entry(slip.lane.0).or_default()[slip.lane.1] = Some((slip.left, SLIP_LANE));
        }
        if let Some(run) = alongside(roads, &slip).filter(|&run| run > 5.) {
            plans.entry(slip.through.0).or_default()[slip.through.1] =
                Some((slip.left != turned, run));
        }
    }
    let mut node = SPLIT_NODE;
    for (i, plan) in plans {
        // Bridges keep their decks: the 3D viewer builds each from one segment.
        let structure = &roads[i].section.structure;
        if structure.kind != StructureKind::Ground || structure.layer != 0 {
            continue;
        }
        for road in split_lanes(&mut roads[i], plan, &mut node) {
            roads.push(road);
        }
    }
}

/// Cut a road where its extra lanes end. The road itself becomes the first piece.
fn split_lanes(road: &mut Road, plan: [Option<(bool, f64)>; 2], node: &mut i64) -> Vec<Road> {
    let frame = Frame::new(road.line[0]);
    let line = road.line.iter().map(|&p| frame.local(p)).collect::<Ring>();
    let length = line_length(&line);
    let [first, last] = plan;
    if let (Some((a, s)), Some((b, t))) = (first, last)
        && a == b
        && s + t > length - 0.5 * SLIP_LANE
    {
        // One lane serves both.
        road.section = road.section.widened(a);
        return Vec::new();
    }
    // Leave room for the road itself and its tapers.
    let most = length
        * if first.is_some() && last.is_some() {
            0.35
        } else {
            0.6
        };
    let mut pieces = Vec::new();
    let mut from = 0.;
    if let Some((left, run)) = first {
        from = run.min(most);
        pieces.push((0., from, road.section.widened(left)));
    }
    let to = last.map_or(length, |(_, run)| length - run.min(most));
    pieces.push((from, to, road.section.clone()));
    if let Some((left, _)) = last {
        pieces.push((to, length, road.section.widened(left)));
    }
    let count = pieces.len();
    let [mut start, finish] = road.nodes;
    let mut built = Vec::new();
    for (k, (from, to, section)) in pieces.into_iter().enumerate() {
        let mut points = frame.line(&stretch(&line, from, to));
        let mut end = finish;
        // Keep the shared ends exact.
        if k == 0 {
            points[0] = road.line[0];
        }
        if k + 1 == count {
            if let (Some(p), Some(&q)) = (points.last_mut(), road.line.last()) {
                *p = q;
            }
        } else {
            *node += 1;
            end = *node;
        }
        built.push(Road {
            source: road.source,
            nodes: [start, end],
            line: points,
            section,
        });
        start = end;
    }
    let rest = built.split_off(1);
    if let Some(piece) = built.pop() {
        *road = piece;
    }
    rest
}
