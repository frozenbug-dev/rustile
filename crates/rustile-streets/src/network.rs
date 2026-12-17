//! Join already split road segments by OSM node id. A crossing at a different
//! elevation has no shared endpoint and must never create a junction.

use crate::{
    Approaches, Arm, CrossSection, Crossing, Frame, Junction, Signal, StreetShapes, Stripes,
    crossings::Bounds, junction,
};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{clip::FloatClip, single::SingleFloatOverlay},
    string::clip::ClipRule,
};
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring};
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct RoadSegment<'a> {
    pub nodes: [i64; 2],
    pub line: &'a [WorldPoint],
    pub section: &'a CrossSection,
    pub signals: &'a [Signal],
    pub crossings: &'a [Ring],
}

#[derive(Debug)]
pub struct Network {
    /// Road shapes in input order. Very short segments can disappear after trimming.
    pub roads: Vec<Option<StreetShapes>>,
    pub crossings: Vec<Stripes>,
    pub junctions: BTreeMap<i64, Junction>,
}

/// Construct the junctions first so both ends of each road use the same cuts
/// for polygons, markings, parking spaces, arrows and stop bars.
pub fn render_network(segments: &[RoadSegment<'_>]) -> Network {
    render_network_with_crossings(segments, &[])
}

/// Cut crossing ways to the joined carriageways before placing stop bars.
pub fn render_network_with_crossings(
    segments: &[RoadSegment<'_>],
    crossings: &[Crossing],
) -> Network {
    let mut ends = BTreeMap::<i64, Vec<(usize, usize)>>::new();
    let mut contexts = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        for (end, node) in s.nodes.into_iter().enumerate() {
            // Negative ids connect walking elevations without creating motor junctions.
            if node >= 0 {
                ends.entry(node).or_default().push((i, end));
            }
        }
        contexts.push(Approaches {
            signals: s.signals,
            crossings: s.crossings,
            ..Approaches::default()
        });
    }
    let mut junctions = BTreeMap::new();
    for (node, roads) in ends {
        if roads.len() < 2 {
            continue;
        }
        let arms = roads
            .iter()
            .map(|&(i, end)| Arm {
                line: segments[i].line,
                section: segments[i].section,
                at_start: end == 0,
            })
            .collect::<Vec<_>>();
        let Some(j) = junction(&arms) else {
            continue;
        };
        for (&(i, end), &trim) in roads.iter().zip(&j.trims) {
            contexts[i].trims[end] = trim;
            contexts[i].arms[end] = arms.len();
        }
        junctions.insert(node, j);
    }
    let mut crossings: Vec<_> = crossings
        .iter()
        .filter_map(|c| c.clip(segments, &contexts, &junctions))
        .collect();
    let mut roads = segments
        .iter()
        .zip(contexts)
        .map(|(s, ctx)| {
            if ctx.signals.is_empty() || crossings.is_empty() {
                return s.section.render(s.line, &ctx);
            }
            let bounds = Bounds::new(s.line, 1e-7);
            let nearby: Vec<_> = ctx
                .crossings
                .iter()
                .chain(
                    crossings
                        .iter()
                        .filter(|c| c.structure.level() == s.section.structure.level())
                        .flat_map(|c| &c.lines),
                )
                .filter(|line| bounds.meets(line))
                .cloned()
                .collect();
            s.section.render(
                s.line,
                &Approaches {
                    crossings: &nearby,
                    ..ctx
                },
            )
        })
        .collect::<Vec<_>>();
    for crossing in &mut crossings {
        crossing.paint(segments, &roads, &junctions);
    }
    clip_walkways(segments, &mut roads, &junctions);
    Network {
        roads,
        crossings,
        junctions,
    }
}

/// Round ends close the wedge between walking routes that meet at an angle: paths
/// never form junctions, so each one ends square at the shared node otherwise.
const CAP_SIDES: usize = 16;

fn cap(center: [f64; 2], radius: f64) -> Ring {
    let mut ring = (0..CAP_SIDES)
        .map(|i| {
            let a = std::f64::consts::TAU * i as f64 / CAP_SIDES as f64;
            [center[0] + radius * a.cos(), center[1] + radius * a.sin()]
        })
        .collect::<Ring>();
    ring.push(ring[0]);
    ring
}

/// A separately mapped walking route can run inside an inferred lane width or end
/// on a road centerline. Give it round ends, then subtract the finished carriageway
/// at its level.
fn clip_walkways(
    segments: &[RoadSegment<'_>],
    roads: &mut [Option<StreetShapes>],
    junctions: &BTreeMap<i64, Junction>,
) {
    for (i, segment) in segments.iter().enumerate() {
        let section = segment.section;
        if !section.walking_path() {
            continue;
        }
        let Some(path) = &roads[i] else { continue };
        let Some(origin) = path.surface.first().map(|p| p[0][0]) else {
            continue;
        };
        let frame = Frame::new(origin);
        let local = |line: &Ring| line.iter().map(|&p| frame.local(p)).collect::<Ring>();
        let polygon = |p: &Polygon| p.iter().map(local).collect::<Polygon>();
        // Open subway approaches can retain a negative layer up to the crossing.
        // Clip those paths against the surface carriageway while preserving the OSM layer.
        let below_grade =
            section.structure.kind == crate::StructureKind::Ground && section.structure.layer < 0;
        let level = if below_grade {
            0
        } else {
            section.structure.level()
        };
        let width: f64 = section.parts.iter().map(|p| p.width).sum();
        let bounds = Bounds::new(segment.line, width / frame.scale);
        let mask = carriageway(segments, roads, junctions, level, below_grade, &bounds)
            .map(polygon)
            .collect::<Vec<_>>();
        let Some(path) = &mut roads[i] else { continue };
        let radius = width / 2.;
        let caps = [segment.line.first(), segment.line.last()]
            .into_iter()
            .flatten()
            .map(|&p| vec![cap(frame.local(p), radius)])
            .collect::<Vec<_>>();
        let subject = path.surface.iter().map(polygon).collect::<Vec<_>>();
        let rounded = subject.overlay(&caps, OverlayRule::Union, FillRule::NonZero);
        let mut visible = if mask.is_empty() {
            rounded
        } else {
            rounded.overlay(&mask, OverlayRule::Difference, FillRule::NonZero)
        };
        if visible.is_empty() {
            roads[i] = None;
            continue;
        }
        for ring in visible.iter_mut().flatten() {
            *ring = frame.line(ring);
        }
        path.surface = visible;
        if let [walk] = path.parts.as_mut_slice() {
            walk.clone_from(&path.surface);
        } else if !mask.is_empty() {
            for strip in &mut path.parts {
                let subject = strip.iter().map(polygon).collect::<Vec<_>>();
                *strip = subject.overlay(&mask, OverlayRule::Difference, FillRule::NonZero);
                for ring in strip.iter_mut().flatten() {
                    *ring = frame.line(ring);
                }
            }
        }
        let rule = ClipRule {
            invert: true,
            boundary_included: false,
        };
        if mask.is_empty() {
            continue;
        }
        path.edges = path
            .edges
            .iter()
            .map(local)
            .flat_map(|edge| edge.clip_by(&mask, FillRule::NonZero, rule))
            .map(|edge| frame.line(&edge))
            .collect();
    }
}

/// Finished lane and junction footprints shared by walkway cuts and zebra paint.
pub(super) fn carriageway<'a>(
    segments: &'a [RoadSegment<'_>],
    roads: &'a [Option<StreetShapes>],
    junctions: &'a BTreeMap<i64, Junction>,
    level: i8,
    below_grade: bool,
    bounds: &'a Bounds,
) -> impl Iterator<Item = &'a Polygon> {
    let lanes = segments
        .iter()
        .zip(roads.iter())
        .filter_map(move |(road, shapes)| {
            (road.section.structure.level() == level)
                .then_some((road.section, shapes.as_ref()?))
        })
        .flat_map(|(road, shapes)| road.parts.iter().zip(&shapes.parts))
        // An open descent cannot continue through a cycle track beside the road.
        .filter(move |(part, _)| {
            part.kind.carriageway()
                || (below_grade && matches!(part.kind, crate::PartKind::CycleTrack(_)))
        })
        .flat_map(|(_, areas)| areas);
    let junctions = junctions
        .values()
        .filter(move |j| j.structure.level() == level)
        .flat_map(|j| &j.carriageway);
    lanes.chain(junctions).filter(move |p| bounds.meets(&p[0]))
}
