//! Street strips and markings for the z15 overlay.

mod bridge;
pub use bridge::{BridgeHeights, BridgeNode, DeckSample};
mod codec;
pub use codec::{Decoder, Encoder};
mod connectivity;
pub use connectivity::Connectivity;
mod crossings;
pub use crossings::{Crossing, Stripes};
mod divided;
mod junction;
mod lanes;
pub use lanes::{PocketArm, PocketShifts, Road, add_slip_lanes, pocket_shifts};
mod markings;
mod network;
pub use network::{
    Network, RoadSegment, render_network, render_network_with_connectivity,
    render_network_with_crossings,
};
mod offset;
mod parking;
pub use parking::round_parking_lot;
mod section;
mod structure;
mod tunnel;
pub use junction::{Arm, Beyond, Junction, junction};
pub use markings::{Approaches, Arrow, Signal};
pub use section::{CrossSection, ParkingOrientation, RoadClass};
pub use structure::{Structure, StructureKind};
pub use tunnel::{Portal, tunnel_portals};
#[cfg(test)]
mod tests;

use offset::Side;
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring, WORLD_METERS, line_length};
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    Driving(Direction),
    Sidewalk,
    Footway,
    Path,
    Steps,
    Pedestrian,
    Bus(Direction),
    Turn,
    Parking(ParkingOrientation),
    CycleLane(Direction),
    CycleTrack(Direction),
    Shoulder,
}

#[derive(Debug, Clone, Copy)]
pub struct StreetPart {
    pub kind: PartKind,
    /// Strip width in metres.
    pub width: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkingKind {
    Center,
    Lane,
    Cycle,
    CycleCrossing,
    Edge,
    Bus,
    Parking,
    ParkingSpace,
    Stop,
    /// The edge of a tread, across a staircase.
    Step,
}

/// Street geometry in world coordinates. Parts are in cross-section order from left to right.
#[derive(Debug)]
pub struct StreetShapes {
    /// Distances in metres to the junction cuts at either end.
    pub trims: [f64; 2],
    pub surface: Vec<Polygon>,
    pub parts: Vec<Vec<Polygon>>,
    pub markings: Vec<(MarkingKind, Ring)>,
    /// Left and right outlines, split where a standalone sidewalk meets asphalt.
    pub edges: Vec<Ring>,
    pub arrows: Vec<Arrow>,
    pub oneway: Option<Ring>,
}

/// Local metres east and north of the first node. Mercator scale varies with latitude.
struct Frame {
    origin: WorldPoint,
    scale: f64,
}

impl Frame {
    fn new(origin: WorldPoint) -> Self {
        Self {
            origin,
            scale: WORLD_METERS / ((1.0 - 2.0 * origin[1]) * PI).cosh(),
        }
    }

    fn local(&self, p: WorldPoint) -> [f64; 2] {
        [
            (p[0] - self.origin[0]) * self.scale,
            (self.origin[1] - p[1]) * self.scale,
        ]
    }

    fn world(&self, p: [f64; 2]) -> WorldPoint {
        [
            self.origin[0] + p[0] / self.scale,
            self.origin[1] - p[1] / self.scale,
        ]
    }

    fn line(&self, points: &[[f64; 2]]) -> Ring {
        points.iter().map(|&p| self.world(p)).collect()
    }

    fn band(&self, left: &Side, right: &Side) -> Vec<Polygon> {
        let mut polygons = left.band(right);
        for p in polygons.iter_mut().flatten().flatten() {
            *p = self.world(*p);
        }
        polygons
    }
}

/// Trim in metres along the line. Leave at least 10% between nearby junctions.
fn trim(line: &[[f64; 2]], start: f64, end: f64) -> Option<Ring> {
    let length = line_length(line);
    let start = start.clamp(0.0, 0.45 * length);
    let end = length - end.clamp(0.0, 0.45 * length);
    if end - start < 0.05 {
        return None;
    }
    let mut result = Vec::new();
    let mut distance = 0.0;
    for pair in line.windows(2) {
        let [x, y] = pair[0];
        let (dx, dy) = (pair[1][0] - x, pair[1][1] - y);
        let len = dx.hypot(dy);
        let next = distance + len;
        if next > start && distance < end && len > 0.0 {
            let at = |d| {
                let t = (d - distance) / len;
                [x + dx * t, y + dy * t]
            };
            if result.is_empty() {
                result.push(at(start));
            }
            result.push(if next <= end { pair[1] } else { at(end) });
        }
        distance = next;
    }
    result.dedup();
    (result.len() >= 2).then_some(result)
}

/// Build strips along a world line. The line offset is measured in metres from the
/// left edge. Trims are metres from the start and end of the way, respectively.
pub fn build(
    line: &[WorldPoint],
    parts: &[StreetPart],
    line_offset: f64,
    marked: bool,
    trims: [f64; 2],
) -> Option<StreetShapes> {
    if parts.is_empty()
        || parts.iter().any(|p| !p.width.is_finite() || p.width <= 0.0)
        || !line_offset.is_finite()
        || line.iter().flatten().any(|v| !v.is_finite())
    {
        return None;
    }
    let frame = Frame::new(*line.first()?);
    let local: Vec<_> = line.iter().map(|&p| frame.local(p)).collect();
    let line = trim(&local, trims[0], trims[1])?;
    // Round at the shared boundary, so neighbouring lanes use exactly the same edge.
    let side = |d: f64| Side::new(&line, (d * 1000.0 + 0.5).floor() / 1000.0);
    let mut offset = line_offset;
    let mut sides = vec![side(offset)];
    for part in parts {
        offset -= part.width;
        sides.push(side(offset));
    }
    let left = &sides[0];
    let right = &sides[parts.len()];
    let mut markings = Vec::new();
    if marked {
        if parts.len() == 1 && matches!(parts[0].kind, PartKind::CycleTrack(_)) {
            for side in [left, right] {
                markings.push((MarkingKind::CycleCrossing, frame.line(&side.edge)));
            }
        }
        for (pair, boundary) in parts.windows(2).zip(&sides[1..]) {
            if let Some(kind) = MarkingKind::between(pair[0].kind, pair[1].kind) {
                markings.push((kind, frame.line(&boundary.edge)));
            }
        }
    }
    markings::parking(&frame, &line, parts, line_offset, &mut markings);
    if let [
        StreetPart {
            kind: PartKind::Steps,
            width,
        },
    ] = parts
    {
        markings::steps(&frame, &line, line_offset, *width, &mut markings);
    }
    let mut directions = parts.iter().filter_map(|p| match p.kind {
        PartKind::Driving(d) => Some(d),
        _ => None,
    });
    let oneway = directions
        .next()
        .filter(|d| *d != Direction::Both && directions.all(|other| other == *d))
        .map(|d| {
            let mut points = frame.line(&line);
            if d == Direction::Backward {
                points.reverse();
            }
            points
        });
    Some(StreetShapes {
        trims,
        surface: frame.band(left, right),
        parts: sides
            .windows(2)
            .map(|pair| frame.band(&pair[0], &pair[1]))
            .collect(),
        markings,
        edges: vec![frame.line(&left.edge), frame.line(&right.edge)],
        arrows: Vec::new(),
        oneway,
    })
}
