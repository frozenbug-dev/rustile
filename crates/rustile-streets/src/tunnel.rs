//! Open approaches at the transition between a tunnel and the surface.
use crate::{
    Frame, MarkingKind, RoadSegment, StreetPart, StructureKind,
    markings::{beside, sample},
};
use rustile_core::WorldPoint;
use rustile_geom::line_length;
use std::collections::BTreeMap;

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
pub fn tunnel_portals(roads: &[RoadSegment<'_>]) -> Vec<Portal> {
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
    for road in roads {
        if road.section.structure.kind == StructureKind::Tunnel {
            continue;
        }
        for (end, &node) in road.nodes.iter().enumerate() {
            if let Some((count, layer)) = ends.get_mut(&node) {
                *count += 1;
                if road.section.structure.kind == StructureKind::Ground
                    && road.section.structure.layer <= 0
                {
                    approaches.insert(node, (road, end, *layer));
                }
            }
        }
    }
    approaches
        .into_iter()
        .filter_map(|(node, (road, end, layer))| {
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
            let run = (line_length(&line) * fraction).min(60.);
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
                        .and_then(|next| MarkingKind::between(s.kind, next.kind))
                        .filter(|m| road.section.marked || *m != MarkingKind::Lane);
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
