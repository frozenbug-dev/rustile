//! Byte encodings of street inputs, so a build can sort them on disk instead of holding them in
//! memory. Floats are stored bit for bit: a decoded value renders exactly like the original.

use crate::{
    CrossSection, Crossing, Direction, ParkingOrientation, PartKind, RoadClass, Signal, StreetPart,
    Structure, StructureKind,
};
use rustile_core::WorldPoint;

/// Appends little-endian values to a buffer.
#[derive(Debug)]
pub struct Encoder<'a>(pub &'a mut Vec<u8>);

impl Encoder<'_> {
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn point(&mut self, p: WorldPoint) {
        self.f64(p[0]);
        self.f64(p[1]);
    }

    pub fn points(&mut self, points: &[WorldPoint]) {
        self.u32(u32::try_from(points.len()).expect("below 2^32 points"));
        for &p in points {
            self.point(p);
        }
    }

    pub fn str(&mut self, s: Option<&str>) {
        match s {
            None => self.u32(u32::MAX),
            Some(s) => {
                self.u32(u32::try_from(s.len()).expect("short string"));
                self.0.extend_from_slice(s.as_bytes());
            }
        }
    }
}

/// Reads what an [`Encoder`] wrote. Panics on truncated input: the data never leaves the build.
#[derive(Debug)]
pub struct Decoder<'a>(pub &'a [u8]);

impl<'a> Decoder<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head
    }

    pub fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }

    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().expect("4 bytes"))
    }

    pub fn i64(&mut self) -> i64 {
        i64::from_le_bytes(self.take(8).try_into().expect("8 bytes"))
    }

    pub fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.take(8).try_into().expect("8 bytes"))
    }

    pub fn point(&mut self) -> WorldPoint {
        [self.f64(), self.f64()]
    }

    pub fn points(&mut self) -> Vec<WorldPoint> {
        let n = self.u32() as usize;
        (0..n).map(|_| self.point()).collect()
    }

    pub fn str(&mut self) -> Option<&'a str> {
        let n = self.u32();
        (n != u32::MAX)
            .then(|| std::str::from_utf8(self.take(n as usize)).expect("UTF-8 written by encoder"))
    }

    /// The bytes not read yet.
    pub fn rest(&self) -> &'a [u8] {
        self.0
    }
}

fn direction(d: Direction) -> u8 {
    match d {
        Direction::Forward => 0,
        Direction::Backward => 1,
        Direction::Both => 2,
    }
}

fn read_direction(v: u8) -> Direction {
    match v {
        0 => Direction::Forward,
        1 => Direction::Backward,
        _ => Direction::Both,
    }
}

fn part_kind(kind: PartKind) -> [u8; 2] {
    match kind {
        PartKind::Driving(d) => [0, direction(d)],
        PartKind::Sidewalk => [1, 0],
        PartKind::Footway => [2, 0],
        PartKind::Path => [3, 0],
        PartKind::Steps => [4, 0],
        PartKind::Pedestrian => [5, 0],
        PartKind::Bus(d) => [6, direction(d)],
        PartKind::Turn => [7, 0],
        PartKind::Parking(o) => [
            8,
            match o {
                ParkingOrientation::Parallel => 0,
                ParkingOrientation::Diagonal => 1,
                ParkingOrientation::Perpendicular => 2,
            },
        ],
        PartKind::CycleLane(d) => [9, direction(d)],
        PartKind::CycleTrack(d) => [10, direction(d)],
        PartKind::Shoulder => [11, 0],
    }
}

fn read_part_kind([tag, sub]: [u8; 2]) -> PartKind {
    match tag {
        0 => PartKind::Driving(read_direction(sub)),
        1 => PartKind::Sidewalk,
        2 => PartKind::Footway,
        3 => PartKind::Path,
        4 => PartKind::Steps,
        5 => PartKind::Pedestrian,
        6 => PartKind::Bus(read_direction(sub)),
        7 => PartKind::Turn,
        8 => PartKind::Parking(match sub {
            0 => ParkingOrientation::Parallel,
            1 => ParkingOrientation::Diagonal,
            _ => ParkingOrientation::Perpendicular,
        }),
        9 => PartKind::CycleLane(read_direction(sub)),
        10 => PartKind::CycleTrack(read_direction(sub)),
        _ => PartKind::Shoulder,
    }
}

impl Structure {
    pub fn encode(&self, e: &mut Encoder<'_>) {
        e.u8(match self.kind {
            StructureKind::Ground => 0,
            StructureKind::Bridge => 1,
            StructureKind::Tunnel => 2,
            StructureKind::Covered => 3,
        });
        e.str(self.subtype.as_deref());
        e.u8(self.layer as u8);
        e.str(self.surface.as_deref());
    }

    pub fn decode(d: &mut Decoder<'_>) -> Self {
        let kind = match d.u8() {
            0 => StructureKind::Ground,
            1 => StructureKind::Bridge,
            2 => StructureKind::Tunnel,
            _ => StructureKind::Covered,
        };
        Self {
            kind,
            subtype: d.str().map(Box::from),
            layer: d.u8() as i8,
            surface: d.str().map(Box::from),
        }
    }
}

impl CrossSection {
    pub fn encode(&self, e: &mut Encoder<'_>) {
        self.structure.encode(e);
        e.u8(match self.class {
            RoadClass::Fast => 0,
            RoadClass::Link => 1,
            RoadClass::Other => 2,
        });
        e.u32(u32::try_from(self.parts.len()).expect("few parts"));
        for part in &self.parts {
            let [tag, sub] = part_kind(part.kind);
            e.u8(tag);
            e.u8(sub);
            e.f64(part.width);
        }
        e.f64(self.line_offset);
        e.u8(u8::from(self.placed));
        e.u8(u8::from(self.marked));
        e.u32(u32::try_from(self.turns.len()).expect("few turns"));
        for turn in &self.turns {
            e.str(turn.as_deref());
        }
    }

    pub fn decode(d: &mut Decoder<'_>) -> Self {
        let structure = Structure::decode(d);
        let class = match d.u8() {
            0 => RoadClass::Fast,
            1 => RoadClass::Link,
            _ => RoadClass::Other,
        };
        let parts = (0..d.u32())
            .map(|_| StreetPart {
                kind: read_part_kind([d.u8(), d.u8()]),
                width: d.f64(),
            })
            .collect();
        let line_offset = d.f64();
        let placed = d.u8() != 0;
        let marked = d.u8() != 0;
        let turns = (0..d.u32()).map(|_| d.str().map(str::to_owned)).collect();
        Self {
            structure,
            class,
            parts,
            line_offset,
            placed,
            marked,
            turns,
        }
    }
}

impl Signal {
    pub fn encode(&self, e: &mut Encoder<'_>) {
        self.structure.encode(e);
        e.point(self.point);
        e.u8(self.direction.map_or(3, direction));
    }

    pub fn decode(d: &mut Decoder<'_>) -> Self {
        Self {
            structure: Structure::decode(d),
            point: d.point(),
            direction: match d.u8() {
                3 => None,
                v => Some(read_direction(v)),
            },
        }
    }
}

impl Crossing {
    pub fn encode(&self, e: &mut Encoder<'_>) {
        e.i64(self.way_id);
        self.structure.encode(e);
        e.points(&self.line);
        match self.at {
            None => e.u8(0),
            Some(p) => {
                e.u8(1);
                e.point(p);
            }
        }
        e.u8(u8::from(self.mapped));
    }

    pub fn decode(d: &mut Decoder<'_>) -> Self {
        Self {
            way_id: d.i64(),
            structure: Structure::decode(d),
            line: d.points(),
            at: (d.u8() == 1).then(|| d.point()),
            mapped: d.u8() == 1,
        }
    }
}
