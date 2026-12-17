//! Parking bays, lane arrows and stop bars. Distances are in local metres.
use crate::{
    CrossSection, Direction, Frame, MarkingKind, ParkingOrientation, PartKind, Side, StreetPart,
    StreetShapes, build, trim,
};
use rustile_core::WorldPoint;
use rustile_geom::{Ring, line_length};

type Point = [f64; 2];

#[derive(Debug, Clone)]
pub struct Signal {
    pub structure: crate::Structure,
    pub point: WorldPoint,
    pub direction: Option<Direction>,
}

impl Signal {
    pub fn read(point: WorldPoint, tags: &[(&str, &str)]) -> Option<Self> {
        let get = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|p| p.1);
        if !matches!(get("highway"), Some("traffic_signals" | "stop")) {
            return None;
        }
        let direction = match get("traffic_signals:direction").or_else(|| get("direction")) {
            Some("forward") => Some(Direction::Forward),
            Some("backward") => Some(Direction::Backward),
            _ => None,
        };
        Some(Self {
            point,
            direction,
            structure: crate::Structure::read(tags),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Arrow {
    pub point: WorldPoint,
    /// Degrees clockwise from north.
    pub bearing: f64,
    pub turn: String,
}

/// Junction and signal context for a single segment in way order.
#[derive(Debug, Default)]
pub struct Approaches<'a> {
    /// Trim at the start and end, in metres.
    pub trims: [f64; 2],
    /// Number of arms at each end. Only three or more warrant turn arrows.
    pub arms: [usize; 2],
    pub signals: &'a [Signal],
    /// Nearby zebra crossing center lines in world coordinates.
    pub crossings: &'a [Ring],
}

pub(crate) fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Point and forward tangent at a distance along a non-degenerate line.
pub(crate) fn sample(line: &[Point], mut along: f64) -> (Point, Point) {
    let mut last = None;
    for pair in line.windows(2) {
        let len = distance(pair[0], pair[1]);
        if len == 0. {
            continue;
        }
        let d = [
            (pair[1][0] - pair[0][0]) / len,
            (pair[1][1] - pair[0][1]) / len,
        ];
        if along <= len {
            return (
                [
                    pair[0][0] + d[0] * along.max(0.),
                    pair[0][1] + d[1] * along.max(0.),
                ],
                d,
            );
        }
        along -= len;
        last = Some((pair[1], d));
    }
    last.unwrap_or((line[0], [0., 0.]))
}

pub(crate) fn beside(p: Point, d: Point, offset: f64) -> Point {
    [p[0] - d[1] * offset, p[1] + d[0] * offset]
}

pub(super) fn project(line: &[Point], p: Point) -> (f64, f64) {
    let mut best = (f64::INFINITY, 0.);
    let mut along = 0.;
    for s in line.windows(2) {
        let [x, y] = s[0];
        let (dx, dy) = (s[1][0] - x, s[1][1] - y);
        let len = dx.hypot(dy);
        if len == 0. {
            continue;
        }
        let t = (((p[0] - x) * dx + (p[1] - y) * dy) / (len * len)).clamp(0., 1.);
        let dist = distance(p, [x + t * dx, y + t * dy]);
        if dist < best.0 {
            best = (dist, along + t * len);
        }
        along += len;
    }
    best
}

fn clear(stop: &[Point; 2], crossing: &[Point]) -> bool {
    let side = |line: &[Point], p: Point| {
        (line[1][0] - line[0][0]) * (p[1] - line[0][1])
            - (line[1][1] - line[0][1]) * (p[0] - line[0][0])
    };
    crossing.windows(2).all(|s| {
        let intersects =
            side(stop, s[0]) * side(stop, s[1]) < 0. && side(s, stop[0]) * side(s, stop[1]) < 0.;
        !intersects
            && s.iter().all(|&p| project(stop, p).0 >= 2.2)
            && stop.iter().all(|&p| project(s, p).0 >= 2.2)
    })
}

/// Tread edges across a staircase, every 0.4 m along its trimmed centreline and
/// centred on it. OSM rarely gives the number of steps, so the spacing only shows
/// that this is a staircase, not where its steps are.
pub(super) fn steps(
    frame: &Frame,
    line: &[Point],
    left: f64,
    width: f64,
    out: &mut Vec<(MarkingKind, Ring)>,
) {
    const TREAD: f64 = 0.4;
    let length: f64 = line.windows(2).map(|p| distance(p[0], p[1])).sum();
    let count = (length / TREAD).floor() as usize;
    let start = (length - count as f64 * TREAD) / 2.;
    for i in 0..=count {
        let (p, d) = sample(line, start + i as f64 * TREAD);
        let edge = [beside(p, d, left - 0.1), beside(p, d, left - width + 0.1)];
        out.push((MarkingKind::Step, frame.line(&edge)));
    }
}

pub(super) fn parking(
    frame: &Frame,
    line: &[Point],
    parts: &[StreetPart],
    mut offset: f64,
    out: &mut Vec<(MarkingKind, Ring)>,
) {
    for (i, p) in parts.iter().enumerate() {
        offset -= p.width;
        let PartKind::Parking(orientation) = p.kind else {
            continue;
        };
        let center = Side::new(line, offset + p.width / 2.).edge;
        let angle = 60_f64.to_radians();
        let (spacing, slant) = match orientation {
            ParkingOrientation::Parallel => (5.5, 0.),
            ParkingOrientation::Perpendicular => (2.5, 0.),
            ParkingOrientation::Diagonal => (2.5 / angle.sin(), p.width / angle.tan()),
        };
        let length = line_length(&center);
        let count = ((length - 1. - slant) / spacing + 1e-6).floor() as usize;
        if count == 0 {
            continue;
        }
        let (side, lane) = parts[..i]
            .iter()
            .rev()
            .find(|p| p.kind.travel())
            .map_or_else(
                || (-1., parts[i + 1..].iter().find(|p| p.kind.travel())),
                |p| (1., Some(p)),
            );
        let travel = match lane.and_then(|p| p.kind.traffic()) {
            Some(Direction::Forward) => 1.,
            Some(Direction::Backward) => -1.,
            _ => side,
        };
        for j in 0..=count {
            let at = (length - spacing * count as f64) / 2. + j as f64 * spacing;
            let (mid, _) = sample(&center, at);
            let a = sample(&center, at - 0.5).0;
            let b = sample(&center, at + 0.5).0;
            let len = distance(a, b);
            if len < 1e-8 {
                continue;
            }
            let d = [(b[0] - a[0]) / len, (b[1] - a[1]) / len];
            let end = |sign: f64| {
                let shift = sign * travel * slant / 2.;
                beside(
                    [mid[0] - d[0] * shift, mid[1] - d[1] * shift],
                    d,
                    sign * side * p.width / 2.,
                )
            };
            out.push((MarkingKind::ParkingSpace, frame.line(&[end(1.), end(-1.)])));
        }
    }
}

fn canonical(turn: &str) -> String {
    [
        "sharp_left",
        "left",
        "slight_left",
        "merge_to_left",
        "through",
        "merge_to_right",
        "slight_right",
        "right",
        "sharp_right",
    ]
    .into_iter()
    .filter(|v| turn.split(';').any(|s| s.trim().eq_ignore_ascii_case(v)))
    .collect::<Vec<_>>()
    .join(";")
}

impl CrossSection {
    /// Construct lane geometry and markings from a world line and nearby mapped features.
    pub fn render(&self, line: &[WorldPoint], ctx: &Approaches<'_>) -> Option<StreetShapes> {
        let mut shapes = build(line, &self.parts, self.line_offset, self.marked, ctx.trims)?;
        let frame = Frame::new(line[0]);
        let local = |points: &[Point]| points.iter().map(|&p| frame.local(p)).collect::<Ring>();
        let road = local(line);
        let [start, end] = ctx.trims;
        let trimmed = trim(&road, start, end)?;
        self.arrows(&frame, &trimmed, ctx.arms, &mut shapes.arrows);
        let crossings: Vec<_> = ctx.crossings.iter().map(|c| local(c)).collect();
        let length = line_length(&road);
        let first = start.clamp(0., 0.45 * length) + 0.5;
        let last = length - end.clamp(0., 0.45 * length) - 0.5;
        for signal in ctx.signals {
            if signal.structure.level() != self.structure.level() {
                continue;
            }
            let (dist, pos) = project(&road, frame.local(signal.point));
            if dist > 0.5 {
                continue;
            }
            for (direction, step) in [(Direction::Forward, 1.), (Direction::Backward, -1.)] {
                if signal
                    .direction
                    .is_some_and(|d| d != direction && d != Direction::Both)
                {
                    continue;
                }
                let Some((left, right)) = self.lane_offsets(direction) else {
                    continue;
                };
                let mut at = if step > 0. {
                    (pos - 1.).min(last)
                } else {
                    (pos + 1.).max(first)
                };
                while at >= first && at <= last {
                    let (p, d) = sample(&road, at);
                    let bar = [beside(p, d, left), beside(p, d, right)];
                    if crossings.iter().all(|c| clear(&bar, c)) {
                        shapes.markings.push((MarkingKind::Stop, frame.line(&bar)));
                        break;
                    }
                    at -= step * 0.25;
                }
            }
        }
        Some(shapes)
    }

    fn lane_offsets(&self, direction: Direction) -> Option<(f64, f64)> {
        let mut left = None;
        let mut right = 0.;
        let mut offset = self.line_offset;
        for p in &self.parts {
            if p.kind.traffic() == Some(direction) {
                left.get_or_insert(offset);
                right = offset - p.width;
            }
            offset -= p.width;
        }
        left.map(|l| (l, right))
    }

    fn arrows(&self, frame: &Frame, line: &[Point], arms: [usize; 2], out: &mut Vec<Arrow>) {
        let mut offset = self.line_offset;
        for (p, restriction) in self.parts.iter().zip(&self.turns) {
            offset -= p.width;
            let Some(turn) = restriction
                .as_deref()
                .map(canonical)
                .filter(|v| !v.is_empty())
            else {
                continue;
            };
            let reverse = match p.kind.traffic() {
                Some(Direction::Forward) if arms[1] >= 3 => false,
                Some(Direction::Backward) if arms[0] >= 3 => true,
                _ => continue,
            };
            let mut center = Side::new(line, offset + p.width / 2.).edge;
            if reverse {
                center.reverse();
            }
            let length = line_length(&center);
            for tip in [length - 3., length - 33.] {
                if tip < 6. {
                    break;
                }
                let a = sample(&center, tip - 5.).0;
                let b = sample(&center, tip).0;
                let bearing = (b[0] - a[0])
                    .atan2(b[1] - a[1])
                    .to_degrees()
                    .rem_euclid(360.);
                out.push(Arrow {
                    point: frame.world(sample(&center, tip - 2.5).0),
                    bearing: (bearing * 10.).round() / 10.,
                    turn: turn.clone(),
                });
            }
        }
    }
}
