//! Marked pedestrian crossings, clipped to the asphalt between curbs.
use crate::{
    Approaches, Frame, Junction, RoadSegment, Side,
    markings::{beside, distance, project, sample},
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
}

#[derive(Debug)]
pub struct Stripes {
    pub way_id: i64,
    pub structure: crate::Structure,
    /// Clipped centrelines in world coordinates, used to set back stop bars.
    pub(crate) lines: Vec<Ring>,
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
            // Centre half-metre bars at one-metre intervals along each crossing.
            let count = length.round() as u32;
            let mut bars = Vec::new();
            for i in 0..count {
                let along = f64::midpoint(length - f64::from(count), 1.) + f64::from(i);
                let (p, d) = sample(&path, along);
                let corner =
                    |offset, side| beside([p[0] + offset * d[0], p[1] + offset * d[1]], d, side);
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
            .filter(|part| {
                self.at
                    .is_none_or(|at| project(part, frame.local(at)).0 < 0.05)
            })
            .map(|part| frame.line(&part))
            .collect();
        (!lines.is_empty()).then_some(Stripes {
            way_id: self.way_id,
            structure: self.structure.clone(),
            lines,
            polygons: Vec::new(),
        })
    }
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
