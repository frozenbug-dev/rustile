//! Open approaches at the transition between a tunnel and the surface.
use crate::{
    CrossSection, Frame, MarkingKind, RoadSegment, Side, StreetPart, StructureKind,
    crossings::{Bounds, intersects},
    markings::{beside, sample},
};
use i_overlay::{core::fill_rule::FillRule, float::clip::FloatClip, string::clip::ClipRule};
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring, line_length};
use std::collections::BTreeMap;

impl CrossSection {
    /// A short tunnel at layer zero may simply describe the space below a
    /// raised deck. Require a crossing and majority coverage so a nearby
    /// bridge cannot flatten a long tunnel or one running alongside it.
    pub fn is_level_underpass<'a>(
        &self,
        line: &[WorldPoint],
        nearby: impl Iterator<Item = (&'a [WorldPoint], &'a Self)>,
    ) -> bool {
        if self.structure.kind != StructureKind::Tunnel
            || self.structure.layer != 0
            || self.structure.subtype.is_some()
            || line.len() < 2
        {
            return false;
        }
        let frame = Frame::new(line[0]);
        let local =
            |points: &[WorldPoint]| points.iter().map(|&p| frame.local(p)).collect::<Ring>();
        let path = local(line);
        let length = line_length(&path);
        // Keep the entire search within the street tile's neighbourhood (metres).
        if length <= 0. || length > 80. {
            return false;
        }
        let bounds = Bounds::new(line, 0.);
        let mut decks = Vec::new();
        for (axis, section) in nearby {
            let structure = &section.structure;
            if structure.kind != StructureKind::Bridge
                || structure.level() <= 0
                || !bounds.meets(axis)
            {
                continue;
            }
            let mut axis = local(axis);
            axis.dedup();
            if !intersects(&path, &axis) {
                continue;
            }
            let left = section.line_offset;
            let right = left - section.parts.iter().map(|p| p.width).sum::<f64>();
            decks.extend(Side::new(&axis, left).band(&Side::new(&axis, right)));
        }
        let rule = ClipRule {
            invert: false,
            boundary_included: true,
        };
        !decks.is_empty()
            && path
                .clip_by(&decks, FillRule::NonZero, rule)
                .iter()
                .map(|part| line_length(part))
                .sum::<f64>()
                > length / 2.
    }
}

#[derive(Debug)]
pub struct Portal {
    pub node: i64,
    pub layer: i8,
    /// Strips from left to right looking out of the tunnel, with the line on their right.
    pub strips: Vec<(StreetPart, Option<MarkingKind>)>,
    /// World coordinates from the mouth outwards, evenly spaced along the approach.
    pub points: Vec<WorldPoint>,
    /// Approach length and estimated floor depth at the mouth, in metres.
    pub run: f64,
    pub depth: f64,
}

/// Only a single through connection identifies an unambiguous approach. Never
/// excavate a surface intersection or place portals between adjacent tunnel ways.
pub fn tunnel_portals(roads: &[RoadSegment<'_>], network: &crate::Network) -> Vec<Portal> {
    let mut ends = BTreeMap::new();
    for road in roads.iter().filter(|r| {
        let s = &r.section.structure;
        // A building passage can carry layer=-1 simply to put the roof above it.
        s.kind == StructureKind::Tunnel && s.subtype.as_deref() != Some("building_passage")
    }) {
        for node in road.nodes {
            let entry = ends
                .entry(node)
                .or_insert((0_u32, road.section.structure.layer));
            entry.0 += 1;
        }
    }
    if ends.is_empty() {
        return Vec::new();
    }
    let mut approaches = BTreeMap::new();
    for (index, road) in roads.iter().enumerate() {
        if road.section.structure.kind == StructureKind::Tunnel {
            continue;
        }
        for (end, &node) in road.nodes.iter().enumerate() {
            if let Some((count, layer)) = ends.get_mut(&node) {
                *count += 1;
                if road.section.structure.kind == StructureKind::Ground
                    && road.section.structure.layer <= 0
                {
                    approaches.insert(node, (index, end, *layer));
                }
            }
        }
    }
    approaches
        .into_iter()
        .filter_map(|(node, (index, end, layer))| {
            let road = &roads[index];
            if ends[&node].0 != 2 {
                return None;
            }
            let frame = Frame::new(*road.line.first()?);
            let mut line = road
                .line
                .iter()
                .map(|&p| frame.local(p))
                .collect::<Vec<_>>();
            let mut parts = road.section.parts.clone();
            let width: f64 = parts.iter().map(|s| s.width).sum();
            let mut offset = road.section.line_offset - width / 2.;
            if end == 1 {
                line.reverse();
                parts.reverse();
                offset = -offset;
            }
            // Two portals sharing a short surface way each get half the approach.
            let fraction = if ends.contains_key(&road.nodes[1 - end]) {
                0.5
            } else {
                0.9
            };
            let length = line_length(&line);
            let mut run = (length * fraction).min(60.);
            if road.section.walking_path() {
                let surface = &network.roads[index].as_ref()?.surface;
                // Keep the entire mouth at the tagged endpoint. Stop short of the
                // first carriageway even if the footway resumes on the far side.
                let visible = visible_approach(&line, surface, &frame)?;
                if visible < length - 0.001 {
                    run = run.min(visible - width / 2.);
                }
            }
            if run < 4. || width < 0.5 {
                return None;
            }
            let depth = (run * 0.18).min(if node < 0 { 3. } else { 5.4 });
            let count = (run / 3.).ceil() as u32;
            let points = (0..=count)
                .map(|i| {
                    let (p, d) = sample(&line, run * f64::from(i) / f64::from(count));
                    frame.world(beside(p, d, offset))
                })
                .collect();
            let strips = parts
                .iter()
                .enumerate()
                .map(|(i, &s)| {
                    let marking = parts
                        .get(i + 1)
                        .filter(|_| road.section.marked)
                        .and_then(|next| MarkingKind::between(s.kind, next.kind));
                    (s, marking)
                })
                .collect();
            Some(Portal {
                node,
                layer,
                strips,
                points,
                run,
                depth,
            })
        })
        .collect()
}

/// Length in metres of the continuous walking surface from the tunnel mouth.
fn visible_approach(line: &Ring, surface: &[Polygon], frame: &Frame) -> Option<f64> {
    let mask = surface
        .iter()
        .map(|polygon| {
            polygon
                .iter()
                .map(|ring| ring.iter().map(|&p| frame.local(p)).collect::<Ring>())
                .collect::<Polygon>()
        })
        .collect::<Vec<_>>();
    let rule = ClipRule {
        invert: false,
        boundary_included: true,
    };
    line.clip_by(&mask, FillRule::NonZero, rule)
        .into_iter()
        .find_map(|piece| {
            let near = |p: &WorldPoint| (p[0] - line[0][0]).hypot(p[1] - line[0][1]) < 0.001;
            (near(piece.first()?) || near(piece.last()?)).then(|| line_length(&piece))
        })
}
