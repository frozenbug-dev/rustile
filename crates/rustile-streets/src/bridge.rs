//! Illustrative elevations for bridge decks. The sparse graph spans tile boundaries,
//! so splitting a way or loading a different set of tiles cannot move an approach.
use crate::{
    CrossSection, Frame, PartKind, RoadSegment,
    markings::{beside, distance, sample},
};
use rustile_core::WorldPoint;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
};

const GRADE: f64 = 0.15;
fn grade(section: &CrossSection) -> f64 {
    if section.parts.len() == 1 && section.parts[0].kind == PartKind::Steps {
        0.5
    } else {
        GRADE
    }
}
fn peak(layer: i8) -> u32 {
    5500 * u32::from(layer.max(1).unsigned_abs())
}

#[derive(Debug, Default)]
pub struct BridgeNode {
    arms: Vec<(i64, u32, u32)>,
}

impl BridgeNode {
    /// Add a bridge arm to its endpoint. Costs are vertical millimetres at the
    /// assumed approach grade. A surface connection anchors this node at zero.
    pub fn connect(&mut self, other: i64, line: &[WorldPoint], section: &CrossSection) {
        let frame = Frame::new(line[0]);
        let length: f64 = line.windows(2).map(|p| distance(p[0], p[1])).sum();
        self.arms.push((
            other,
            (length * frame.scale * grade(section) * 1000.).round() as u32,
            peak(section.structure.layer),
        ));
    }
}

#[derive(Debug)]
pub struct BridgeHeights(BTreeMap<i64, u32>);

impl BridgeHeights {
    /// Propagate the lowest reachable deck elevation from all abutments and
    /// level changes. Closed loops without a surface connection stay raised.
    pub fn solve(nodes: &BTreeMap<i64, (BridgeNode, bool)>) -> Self {
        let mut heights = BTreeMap::new();
        let mut queue = BinaryHeap::new();
        for (&id, (node, ground)) in nodes {
            let z = if *ground || node.arms.len() < 2 {
                0
            } else {
                node.arms.iter().map(|a| a.2).min().unwrap_or_default()
            };
            heights.insert(id, z);
            queue.push(Reverse((z, id)));
        }
        while let Some(Reverse((z, id))) = queue.pop() {
            if heights[&id] != z {
                continue;
            }
            for &(other, cost, _) in &nodes[&id].0.arms {
                let next = z.saturating_add(cost);
                if let Some(h) = heights.get_mut(&other)
                    && next < *h
                {
                    *h = next;
                    queue.push(Reverse((next, other)));
                }
            }
        }
        Self(heights)
    }

    /// Elevation in metres shared by all cuts around a junction.
    pub fn height(&self, node: i64) -> Option<f64> {
        self.0.get(&node).map(|&z| f64::from(z) / 1000.)
    }

    /// Sample the deck centre in metres, including both endpoints. Point samples
    /// retain their heights and bearings when a tile clips the road polygon.
    pub fn samples(&self, road: &RoadSegment<'_>, trims: [f64; 2]) -> Vec<DeckSample> {
        let frame = Frame::new(road.line[0]);
        let line: Vec<_> = road.line.iter().map(|&p| frame.local(p)).collect();
        let Some(line) = crate::trim(&line, trims[0], trims[1]) else {
            return Vec::new();
        };
        let length: f64 = line.windows(2).map(|p| distance(p[0], p[1])).sum();
        if length < 0.05 {
            return Vec::new();
        }
        let width: f64 = road.section.parts.iter().map(|p| p.width).sum();
        let [a, b] = road.nodes.map(|n| f64::from(self.0[&n]) / 1000.);
        let top = f64::from(peak(road.section.structure.layer)) / 1000.;
        // Trimming can shorten the available ramp. Both cuts must still meet
        // their junction, even if the remaining pitch exceeds the nominal grade.
        let grade = grade(road.section).max((b - a).abs() / length);
        let count = ((length / 5.).ceil() as u32).max(2);
        (0..=count)
            .map(|i| {
                let s = length * f64::from(i) / f64::from(count);
                let (p, d) = sample(&line, s);
                let height = (a + s * grade).min(b + (length - s) * grade).min(top);
                DeckSample {
                    point: frame.world(beside(p, d, road.section.line_offset - width / 2.)),
                    bearing: d[0].atan2(d[1]).to_degrees().rem_euclid(360.),
                    height,
                    width,
                    depth: if road.nodes[0] < 0 {
                        0.45
                    } else {
                        (0.85 + width * 0.055).clamp(1.05, 2.1)
                    },
                }
            })
            .collect()
    }
}

/// World position, clockwise degrees from north and estimated dimensions in metres.
#[derive(Debug)]
pub struct DeckSample {
    pub point: WorldPoint,
    pub bearing: f64,
    pub height: f64,
    pub width: f64,
    pub depth: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approach_crosses_splits_and_respects_lower_spans() {
        let node = |a, b, h| {
            (
                BridgeNode {
                    arms: vec![(a, 1500, h), (b, 1500, h)],
                },
                false,
            )
        };
        let mut graph = BTreeMap::from([
            (1, node(4, 2, 11000)),
            (2, node(1, 3, 11000)),
            (3, node(2, 4, 5500)),
            (4, node(3, 1, 5500)),
        ]);
        let heights = BridgeHeights::solve(&graph);
        assert_eq!(heights.0[&2], 7000);
        graph.get_mut(&1).unwrap().1 = true;
        let heights = BridgeHeights::solve(&graph);
        assert_eq!(heights.0[&2], 1500);
        assert_eq!(heights.0[&3], 3000);
    }
}
