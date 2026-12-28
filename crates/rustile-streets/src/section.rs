//! OSM cross-sections, ordered left to right looking along the way.

use crate::{Direction, MarkingKind, PartKind, StreetPart};
use Direction::{Backward, Both, Forward};
use PartKind::{Bus, CycleLane, CycleTrack, Driving, Parking, Shoulder, Sidewalk, Turn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkingOrientation {
    Parallel,
    Diagonal,
    Perpendicular,
}

/// Which roads merge and part at speed, with lanes to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoadClass {
    /// One carriageway of a motorway or trunk road.
    Fast,
    /// A slip road: `highway=*_link`.
    Link,
    #[default]
    Other,
}

#[derive(Debug, Clone)]
pub struct CrossSection {
    pub structure: crate::Structure,
    pub class: RoadClass,
    pub parts: Vec<StreetPart>,
    /// Metres from the left edge to the OSM line.
    pub line_offset: f64,
    /// A `placement` tag says where the line runs, so `line_offset` is not a guess.
    pub placed: bool,
    pub marked: bool,
    /// Raw turn restrictions by strip, in way order.
    pub turns: Vec<Option<String>>,
}

impl Direction {
    pub(crate) fn reverse(self) -> Self {
        match self {
            Forward => Backward,
            Backward => Forward,
            Both => Both,
        }
    }
}

impl PartKind {
    pub fn is_pedestrian(self) -> bool {
        matches!(
            self,
            Sidewalk | Self::Footway | Self::Path | Self::Steps | Self::Pedestrian
        )
    }

    /// Apply to closed ways or multipolygon relations. A closed footway alone
    /// can be a walking loop, so it needs an explicit area tag.
    pub fn pedestrian_area(tags: &[(&str, &str)]) -> Option<Self> {
        let t = Tags(tags);
        if t.get("indoor") == Some("yes")
            || t.get("area") == Some("no")
            || t.get("footway") == Some("crossing")
        {
            return None;
        }
        let highway = t.get("area:highway").or_else(|| {
            (t.get("area") == Some("yes") || t.get("type") == Some("multipolygon"))
                .then(|| t.get("highway"))
                .flatten()
        })?;
        Self::walk_kind(&t, highway)
    }

    fn walk_kind(t: &Tags<'_>, highway: &str) -> Option<Self> {
        match highway {
            "sidewalk" => Some(Sidewalk),
            "footway" if t.get("footway") == Some("sidewalk") => Some(Sidewalk),
            "footway" => Some(Self::Footway),
            "pedestrian" => Some(Self::Pedestrian),
            "path" | "bridleway" => Some(Self::Path),
            "steps" => Some(Self::Steps),
            _ => None,
        }
    }

    pub(crate) fn traffic(self) -> Option<Direction> {
        match self {
            Driving(d) | Bus(d) => Some(d),
            _ => None,
        }
    }

    /// A lane that moving traffic drives in.
    pub fn travel(self) -> bool {
        self.traffic().is_some() || self == Turn
    }

    pub(crate) fn carriageway(self) -> bool {
        self.travel() || matches!(self, Parking(_) | CycleLane(_) | Shoulder)
    }
}

impl MarkingKind {
    pub(crate) fn between(a: PartKind, b: PartKind) -> Option<Self> {
        match (a.travel(), b.travel()) {
            (true, true) => Some(if a == Turn || b == Turn || a.traffic() != b.traffic() {
                Self::Center
            } else if matches!(a, Bus(_)) || matches!(b, Bus(_)) {
                Self::Bus
            } else {
                Self::Lane
            }),
            (false, false) => None,
            _ => match if a.travel() { b } else { a } {
                CycleLane(_) => Some(Self::Cycle),
                Parking(_) => Some(Self::Parking),
                Shoulder => Some(Self::Edge),
                _ => None,
            },
        }
    }
}

struct Tags<'a>(&'a [(&'a str, &'a str)]);

impl<'a> Tags<'a> {
    fn get(&self, key: &str) -> Option<&'a str> {
        self.0.iter().find(|(k, _)| *k == key).map(|p| p.1)
    }
    fn count(&self, key: &str) -> Option<usize> {
        self.get(key)?.parse::<u8>().ok().map(usize::from)
    }
    fn side(&self, key: &str, side: &str, suffix: &str) -> Option<&'a str> {
        self.get(&format!("{key}:{side}{suffix}"))
            .or_else(|| self.get(&format!("{key}:both{suffix}")))
    }
    fn lanes(&self, key: &str) -> Vec<&'a str> {
        self.get(key)
            .filter(|s| !s.is_empty())
            .map(|s| s.split('|').collect())
            .unwrap_or_default()
    }

    fn parking(&self, side: &str) -> Option<ParkingOrientation> {
        use ParkingOrientation::{Diagonal, Parallel, Perpendicular};
        let orientation = |s| match s {
            "parallel" => Some(Parallel),
            "perpendicular" => Some(Perpendicular),
            "diagonal" => Some(Diagonal),
            _ => None,
        };
        match self.side("parking", side, "") {
            Some("lane" | "street_side" | "on_kerb" | "half_on_kerb" | "shoulder") => Some(
                self.side("parking", side, ":orientation")
                    .and_then(orientation)
                    .unwrap_or(Parallel),
            ),
            Some(_) => None,
            None => match self.side("parking:lane", side, "")? {
                "marked" => Some(Parallel),
                s => orientation(s),
            },
        }
    }

    fn side_parts(&self, left: bool, oneway: Option<Direction>, class: &str) -> Vec<StreetPart> {
        let side = if left { "left" } else { "right" };
        let outer = left == (oneway == Some(Backward));
        let usual = oneway.unwrap_or(if left { Backward } else { Forward });
        let mut parts = Vec::new();
        let mut push = |kind, key: &str, default| {
            let width = self
                .side(key, side, ":width")
                .or_else(|| self.get(&format!("{key}:width")))
                .and_then(metres)
                .unwrap_or(default);
            parts.push(StreetPart { kind, width });
        };
        let enabled = |key: &str, default| {
            self.side(key, side, "").map_or_else(
                || {
                    self.get(key)
                        .map_or(default, |v| matches!(v, "yes" | "both") || v == side)
                },
                |v| v == "yes",
            )
        };
        if enabled(
            "shoulder",
            matches!(class, "motorway" | "trunk") && oneway.is_some() && outer,
        ) {
            push(Shoulder, "shoulder", 1.5);
        }
        let cycle = self
            .side("cycleway", side, "")
            .or_else(|| {
                self.get("cycleway")
                    .filter(|v| oneway.is_none() || outer != v.starts_with("opposite"))
            })
            .unwrap_or("");
        let dir = match self.side("cycleway", side, ":oneway") {
            Some("no") => Both,
            Some("-1") => Backward,
            Some("yes") => Forward,
            _ if cycle.starts_with("opposite_") => usual.reverse(),
            _ => usual,
        };
        let cycle = cycle.trim_start_matches("opposite_");
        if cycle == "lane" {
            push(CycleLane(dir), "cycleway", 1.5);
        }
        if let Some(p) = self.parking(side) {
            let width = match p {
                ParkingOrientation::Parallel => 2.2,
                ParkingOrientation::Diagonal => 4.5,
                ParkingOrientation::Perpendicular => 5.,
            };
            push(Parking(p), "parking", width);
        }
        if cycle == "track" {
            push(CycleTrack(dir), "cycleway", 2.);
        }
        if enabled("sidewalk", false) {
            push(
                Sidewalk,
                "sidewalk",
                if matches!(
                    class.trim_end_matches("_link"),
                    "primary" | "secondary" | "trunk"
                ) {
                    2.
                } else {
                    1.5
                },
            );
        }
        if left {
            parts.reverse();
        }
        parts
    }

    fn apply_bus_tags(
        &self,
        travel: &mut Vec<Lane>,
        highway: &str,
        single: bool,
        oneway: Option<Direction>,
    ) {
        if highway == "busway" {
            for (kind, ..) in travel {
                if let Driving(d) = *kind {
                    *kind = Bus(d);
                }
            }
        } else if !single {
            self.busways(travel, oneway);
        }
    }

    /// On a counted road the outside lane may already be included in the total.
    /// Keep a general traffic lane when the busway is additional or contraflow.
    fn busways(&self, lanes: &mut Vec<Lane>, oneway: Option<Direction>) {
        for left in [true, false] {
            let side = if left { "left" } else { "right" };
            let outer = left == (oneway == Some(Backward));
            let tag = self.side("busway", side, "").or_else(|| {
                self.get("busway")
                    .filter(|v| oneway.is_none() || outer != v.starts_with("opposite"))
            });
            let usual = oneway.unwrap_or(if left { Backward } else { Forward });
            let d = match tag {
                Some("lane") => usual,
                Some("opposite_lane") => usual.reverse(),
                _ => continue,
            };
            let edge = if left { 0 } else { lanes.len() - 1 };
            if lanes[edge].0 == Bus(d) {
                continue;
            }
            if self.count("lanes").is_some()
                && lanes[edge].0 == Driving(d)
                && lanes.iter().filter(|l| l.0.traffic() == Some(d)).count() >= 2
            {
                lanes[edge].0 = Bus(d);
            } else {
                lanes.insert(if left { 0 } else { lanes.len() }, (Bus(d), None, None));
            }
        }
    }

    /// Travel lanes from left to right in the way's direction, with their `turn:lanes` and
    /// `width:lanes` values.
    fn travel_lanes(
        &self,
        oneway: Option<Direction>,
        single: bool,
        default: usize,
        center: usize,
    ) -> Vec<Lane> {
        let mut travel = if single {
            let width = self.lanes("width:lanes").first().and_then(|w| metres(w));
            vec![(Driving(Both), None, width)]
        } else {
            let mut lanes = self.lanes_in(Backward, oneway, default, center);
            let center_width = self.lanes("width:lanes:both_ways");
            lanes.extend((0..center).map(|i| {
                (
                    Turn,
                    self.get("turn:lanes:both_ways").map(str::to_owned),
                    center_width.get(i).and_then(|w| metres(w)),
                )
            }));
            lanes.extend(self.lanes_in(Forward, oneway, default, center));
            lanes
        };
        // On a two-way road a plain `width:lanes` lists every lane left to right in the
        // way's direction. Use it only when no directional widths are given and it
        // names each lane.
        let all = self.lanes("width:lanes");
        if oneway.is_none()
            && !single
            && all.len() == travel.len()
            && travel.iter().all(|l| l.2.is_none())
        {
            for (lane, w) in travel.iter_mut().zip(all) {
                lane.2 = metres(w);
            }
        }
        travel
    }

    fn lanes_in(
        &self,
        d: Direction,
        oneway: Option<Direction>,
        default: usize,
        center: usize,
    ) -> Vec<Lane> {
        if oneway.is_some_and(|o| o != d) {
            return Vec::new();
        }
        let suffix = |dir| {
            if dir == Forward {
                ":forward"
            } else {
                ":backward"
            }
        };
        let key = if oneway.is_some() { "" } else { suffix(d) };
        let turns = self.lanes(&format!("turn:lanes{key}"));
        let widths = self.lanes(&format!("width:lanes{key}"));
        let mut bus = self.lanes(&format!("bus:lanes{key}"));
        if bus.is_empty() {
            bus = self.lanes(&format!("psv:lanes{key}"));
        }
        let explicit = |dir| {
            let s = suffix(dir);
            self.count(&format!("lanes{s}")).or_else(|| {
                let n = self.lanes(&format!("turn:lanes{s}")).len();
                (n > 0).then_some(n)
            })
        };
        let total = self.count("lanes");
        let count = if oneway.is_some() {
            total.filter(|&n| n > 0).unwrap_or({
                if turns.is_empty() {
                    default
                } else {
                    turns.len()
                }
            })
        } else if total == Some(2)
            && center == 0
            && matches!(self.get("oneway"), Some("no" | "false" | "0"))
            && self.get("turn:lanes:forward").is_none()
            && self.get("turn:lanes:backward").is_none()
            && matches!(
                (self.count("lanes:forward"), self.count("lanes:backward")),
                (Some(2), None) | (None, Some(2))
            )
        {
            // A two-lane road explicitly open both ways needs a lane in
            // each direction, even if one count repeats the total.
            1
        } else if let Some(n) = explicit(d) {
            n
        } else if let Some(n) = total {
            let n = n.saturating_sub(center);
            if let Some(other) = explicit(d.reverse()) {
                n.saturating_sub(other)
            } else if d == Forward {
                n.div_ceil(2)
            } else {
                n / 2
            }
        } else {
            1
        };
        let mut lanes: Vec<_> = (0..count)
            .map(|i| {
                let kind = if bus.get(i) == Some(&"designated") {
                    Bus(d)
                } else {
                    Driving(d)
                };
                let turn = turns
                    .get(i)
                    .filter(|s| !s.trim().is_empty() && **s != "none")
                    .map(|v| (*v).to_owned());
                (kind, turn, widths.get(i).and_then(|w| metres(w)))
            })
            .collect();
        if d == Backward {
            lanes.reverse();
        }
        lanes
    }
}

/// A travel lane: its kind, `turn:lanes` value and `width:lanes` value in metres.
type Lane = (PartKind, Option<String>, Option<f64>);

fn metres(value: &str) -> Option<f64> {
    value
        .trim()
        .trim_end_matches('m')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.)
}

impl CrossSection {
    /// Read road strips, walking routes and independently mapped cycle tracks.
    pub fn read(tags: &[(&str, &str)]) -> Option<Self> {
        let t = Tags(tags);
        if t.get("area") == Some("yes") || t.get("indoor") == Some("yes") {
            return None;
        }
        let highway = t.get("highway")?;
        let class = highway.trim_end_matches("_link");
        let oneway = match t.get("oneway") {
            Some("yes" | "1" | "true") => Some(Forward),
            Some("-1" | "reverse") => Some(Backward),
            None if class == "motorway"
                || matches!(t.get("junction"), Some("roundabout" | "circular")) =>
            {
                Some(Forward)
            }
            _ => None,
        };
        let width = match class {
            "motorway" => 3.75,
            "trunk" | "primary" => 3.5,
            "secondary" => 3.25,
            "service" => 2.75,
            "tertiary" | "residential" | "living_street" | "unclassified" | "road" | "busway" => 3.,
            _ => return Self::path(&t, highway, oneway),
        };
        let mut parts = t.side_parts(true, oneway, highway);
        let mut turns = vec![None; parts.len()];
        let center = if oneway.is_none() {
            t.count("lanes:both_ways").unwrap_or(0)
        } else {
            0
        };
        let single = oneway.is_none()
            && [
                "lanes:forward",
                "lanes:backward",
                "turn:lanes:forward",
                "turn:lanes:backward",
            ]
            .iter()
            .all(|k| t.get(k).is_none())
            && t.count("lanes").map_or(class == "service", |n| n == 1);
        let default = if matches!(class, "motorway" | "trunk") {
            2
        } else {
            1
        };
        let mut travel = t.travel_lanes(oneway, single, default, center);
        if travel.is_empty() {
            return None;
        }
        t.apply_bus_tags(&mut travel, highway, single, oneway);
        // Per-lane widths are more specific than a width for the whole carriageway.
        let per_lane = travel.iter().any(|lane| lane.2.is_some());
        for (kind, turn, lane_width) in travel {
            parts.push(StreetPart {
                kind,
                width: lane_width.unwrap_or(width),
            });
            turns.push(turn);
        }
        parts.extend(t.side_parts(false, oneway, highway));
        turns.resize(parts.len(), None);
        if let Some(w) = ["width:carriageway", "width", "est_width"]
            .iter()
            .find_map(|k| t.get(k).and_then(metres))
            .filter(|_| !per_lane)
        {
            let factor = w / parts
                .iter()
                .filter(|p| p.kind.carriageway())
                .map(|p| p.width)
                .sum::<f64>();
            if (0.5..=2.).contains(&factor) {
                for p in parts.iter_mut().filter(|p| p.kind.carriageway()) {
                    p.width *= factor;
                }
            }
        }
        let line_offset = placement(&parts, oneway, &t);
        let marked = t.get("lane_markings") != Some("no")
            && (t.get("lanes").is_some()
                || matches!(
                    class,
                    "motorway" | "trunk" | "primary" | "secondary" | "tertiary"
                ));
        Some(Self {
            structure: crate::Structure::read(tags),
            class: if highway != class {
                RoadClass::Link
            } else if oneway.is_some() && matches!(class, "motorway" | "trunk") {
                RoadClass::Fast
            } else {
                RoadClass::Other
            },
            parts,
            line_offset,
            placed: t.get("placement").is_some() || t.get("placement:forward").is_some(),
            marked,
            turns,
        })
    }
}

fn placement(parts: &[StreetPart], oneway: Option<Direction>, t: &Tags<'_>) -> f64 {
    let middle = parts
        .iter()
        .take_while(|p| !p.kind.travel())
        .map(|p| p.width)
        .sum::<f64>()
        + parts
            .iter()
            .filter(|p| p.kind.travel())
            .map(|p| p.width)
            .sum::<f64>()
            / 2.;
    let Some((position, lane)) = t
        .get(if oneway.is_some() {
            "placement"
        } else {
            "placement:forward"
        })
        .and_then(|v| v.split_once(':'))
    else {
        return middle;
    };
    let d = oneway.unwrap_or(Forward);
    let mut candidates: Vec<_> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| p.kind.traffic() == Some(d))
        .collect();
    if d == Backward {
        candidates.reverse();
    }
    let Some(&(i, p)) = lane
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| candidates.get(n))
    else {
        return middle;
    };
    let start = parts[..i].iter().map(|p| p.width).sum::<f64>();
    match position {
        "middle_of" => start + p.width / 2.,
        "left_of" | "right_of" => {
            if (position == "left_of") == (d == Forward) {
                start
            } else {
                start + p.width
            }
        }
        _ => middle,
    }
}

impl CrossSection {
    /// Standalone walking routes may carry a parallel cycle strip.
    pub fn walking_path(&self) -> bool {
        matches!(self.parts.as_slice(), [walk] | [walk, StreetPart { kind: CycleTrack(_), .. }] if walk.kind.is_pedestrian())
    }

    pub fn is_path(&self) -> bool {
        self.walking_path()
            || matches!(
                self.parts.as_slice(),
                [StreetPart {
                    kind: CycleTrack(_),
                    ..
                }]
            )
    }

    fn path(t: &Tags<'_>, highway: &str, oneway: Option<Direction>) -> Option<Self> {
        let kind = match highway {
            "cycleway" => CycleTrack(oneway.unwrap_or(Both)),
            "path" | "bridleway"
                if t.get("bicycle") == Some("designated")
                    && t.get("foot") != Some("designated") =>
            {
                CycleTrack(Both)
            }
            _ => PartKind::walk_kind(t, highway)?,
        };
        let allowed = |key| matches!(t.get(key), Some("yes" | "designated" | "permissive"));
        // Keep mapped crossings on their own marking and clipping rules.
        let shared = t.get("footway") != Some("crossing")
            && t.get("cycleway") != Some("crossing")
            && match highway {
                "cycleway" => allowed("foot"),
                "footway" | "pedestrian" | "sidewalk" => {
                    allowed("bicycle") && t.get("foot") != Some("no")
                }
                "path" => allowed("foot") && allowed("bicycle"),
                _ => false,
            };
        let width = t
            .get("width")
            .or_else(|| t.get("est_width"))
            .and_then(metres)
            .unwrap_or(match highway {
                _ if shared => 3.,
                "pedestrian" => 5.,
                "path" | "bridleway" => 1.5,
                _ => 2.,
            });
        Some(Self {
            structure: crate::Structure::read(t.0),
            class: RoadClass::Other,
            parts: if shared {
                let width = width / 2.;
                vec![
                    StreetPart {
                        kind: PartKind::walk_kind(t, highway).unwrap_or(PartKind::Path),
                        width,
                    },
                    StreetPart {
                        kind: CycleTrack(oneway.unwrap_or(Both)),
                        width,
                    },
                ]
            } else {
                vec![StreetPart { kind, width }]
            },
            line_offset: width / 2.,
            placed: false,
            marked: matches!(kind, CycleTrack(_))
                && t.get("cycleway") == Some("crossing")
                && !matches!(t.get("crossing"), Some("unmarked" | "no" | "informal"))
                && t.get("crossing:markings") != Some("no"),
            turns: vec![None; if shared { 2 } else { 1 }],
        })
    }
}
