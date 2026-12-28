//! Join already split road segments by OSM node id. A crossing at a different
//! elevation has no shared endpoint and must never create a junction.

use crate::{
    Approaches, Arm, Beyond, CrossSection, Crossing, Frame, Junction, Signal, StreetShapes,
    Stripes,
    crossings::Bounds,
    junction::at_split,
    markings::{project, sample},
};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{clip::FloatClip, single::SingleFloatOverlay},
    string::clip::ClipRule,
};
use rustile_core::WorldPoint;
use rustile_geom::{Polygon, Ring, line_length};
use std::{borrow::Cow, collections::BTreeMap};

#[derive(Debug, Clone, Copy)]
pub struct RoadSegment<'a> {
    pub nodes: [i64; 2],
    pub line: &'a [WorldPoint],
    pub section: &'a CrossSection,
    pub signals: &'a [Signal],
    pub crossings: &'a [Ring],
}

/// Segments and which of their ends meet, by node.
pub(super) type Ends = BTreeMap<i64, Vec<(usize, usize)>>;

impl RoadSegment<'_> {
    /// Direction away from one end, over the first metres, in radians.
    pub(super) fn bearing(&self, end: usize) -> f64 {
        let frame = Frame::new(self.line[if end == 0 { 0 } else { self.line.len() - 1 }]);
        let mut line = self.line.iter().map(|&p| frame.local(p)).collect::<Ring>();
        if end == 1 {
            line.reverse();
        }
        let p = sample(&line, 5_f64.min(line_length(&line) / 2.)).0;
        p[1].atan2(p[0])
    }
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
    render_network_with_connectivity(segments, crossings, &crate::Connectivity::default(), |_| 0)
}

/// The way lookup follows the segment order, including pieces split at slip roads.
pub fn render_network_with_connectivity(
    segments: &[RoadSegment<'_>],
    crossings: &[Crossing],
    connectivity: &crate::Connectivity,
    way: impl Fn(usize) -> i64,
) -> Network {
    let mut ends = Ends::new();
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
    let groups = connectivity.at_nodes(&ends, segments, &way);
    let (mut splits, mut lines) = crate::divided::align(segments, &ends);
    crate::divided::pair_forks(segments, &ends, &groups, &mut splits, &mut lines);
    let crossings = follow(crossings, segments, &lines);
    let segments = &*with_lines(segments, &lines);
    let mut junctions = BTreeMap::new();
    let mut medians = Vec::new();
    for (&node, roads) in &ends {
        if roads.len() < 2 {
            continue;
        }
        let arms = roads
            .iter()
            .map(|&(i, end)| Arm {
                line: segments[i].line,
                section: segments[i].section,
                at_start: end == 0,
                beyond: beyond(segments, &ends, i, end),
            })
            .collect::<Vec<_>>();
        for &(i, end) in roads {
            contexts[i].arms[end] = arms.len();
        }
        let Some((j, median)) = at_split(&arms, splits.get(&node), groups.get(&node)) else {
            continue;
        };
        for (&(i, end), &trim) in roads.iter().zip(&j.trims) {
            contexts[i].trims[end] = trim;
        }
        if let Some(pair) = median {
            medians.push(pair.map(|k| roads[k].0));
        }
        junctions.insert(node, j);
    }
    let mut crossings: Vec<_> = crossings
        .iter()
        .filter_map(|c| match c.at {
            Some(at) => c.place(at, segments, &contexts, &junctions, &ends),
            None => c.clip(segments, &contexts, &junctions),
        })
        .collect();
    let mut roads = segments
        .iter()
        .zip(contexts)
        .enumerate()
        .map(|(i, (s, ctx))| {
            let mut road = render_road(s, &ctx, &crossings)?;
            if ctx.arms.iter().all(|&n| n >= 3) {
                omit_isolated_markings(&mut road, segments, &ends, &junctions, i);
            }
            Some(road)
        })
        .collect::<Vec<_>>();
    for pair in medians {
        clip_median(pair, segments, &mut roads);
    }
    for (node, arms) in &ends {
        if arms.len() < 3 || splits.contains_key(node) {
            continue;
        }
        clip_approaches(arms, segments, &ends, &mut roads, &mut junctions);
        if arms.len() >= 4
            && let Some(j) = junctions.get_mut(node)
        {
            clip_intersection(j, arms, segments, &roads);
        }
    }
    for crossing in &mut crossings {
        crossing.paint(segments, &roads, &junctions);
        crossing.interrupt(&mut roads, &mut junctions, segments);
    }
    clip_walkways(segments, &mut roads, &junctions);
    clip_sidewalks(segments, &ends, &mut roads, &mut junctions);
    Network {
        roads,
        crossings,
        junctions,
    }
}

fn render_road(
    s: &RoadSegment<'_>,
    ctx: &Approaches<'_>,
    crossings: &[Stripes],
) -> Option<StreetShapes> {
    let arrows = s.section.turns.iter().any(Option::is_some);
    if crossings.is_empty() || (ctx.signals.is_empty() && !arrows) {
        return s.section.render(s.line, ctx);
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
            ..*ctx
        },
    )
}

/// Between nearby junctions a road can be trimmed to less than a
/// dash of paint. Keep dividers that continue into either junction.
fn omit_isolated_markings(
    road: &mut StreetShapes,
    segments: &[RoadSegment<'_>],
    ends: &Ends,
    junctions: &BTreeMap<i64, Junction>,
    i: usize,
) {
    let scale = Frame::new(segments[i].line[0]).scale;
    road.markings.retain(|(kind, line)| {
        if *kind == crate::MarkingKind::Lane && line_length(line) * scale < 2. {
            let ends_of = |l: &Ring| [l[0], l[l.len() - 1]];
            return segments[i]
                .nodes
                .iter()
                .filter_map(|node| junctions.get(node))
                .flat_map(|j| &j.markings)
                .filter(|(k, _)| k == kind)
                .flat_map(|(_, l)| ends_of(l))
                .any(|p| {
                    ends_of(line)
                        .iter()
                        .any(|&q| crate::markings::distance(p, q) * scale < 0.1)
                });
        }
        // A short two-way link can exist only for the cross street.
        if *kind != crate::MarkingKind::Center || line_length(line) * scale >= 1. {
            return true;
        }
        let forward = |end| {
            let arm = beyond(segments, ends, i, end)?;
            let d = arm.section.oneway()?;
            Some((d == crate::Direction::Forward) == arm.at_start)
        };
        !matches!((forward(0), forward(1)), (Some(a), Some(b)) if a != b)
    });
}

/// At a narrow median the carriageways can still overlap beyond the
/// junction trims. Do not paint lane lines inside opposing travel lanes.
fn clip_median(
    [back, out]: [usize; 2],
    segments: &[RoadSegment<'_>],
    roads: &mut [Option<StreetShapes>],
) {
    for (i, j) in [(back, out), (out, back)] {
        let Some(other) = &roads[j] else {
            continue;
        };
        let mask: Vec<_> = segments[j]
            .section
            .parts
            .iter()
            .zip(&other.parts)
            .filter(|(p, _)| p.kind.travel())
            .flat_map(|(_, a)| a.iter().cloned())
            .collect();
        if let Some(road) = &mut roads[i] {
            clip_dividers(
                &mut road.markings,
                &mask,
                Frame::new(segments[i].line[0]).scale,
            );
        }
    }
}

/// At a multi-arm crossing a long taper can overlap the surface
/// beyond a shorter cut. Leave the existing road markings there.
fn clip_intersection(
    junction: &mut Junction,
    arms: &[(usize, usize)],
    segments: &[RoadSegment<'_>],
    roads: &[Option<StreetShapes>],
) {
    if !junction
        .markings
        .iter()
        .any(|(kind, _)| *kind == crate::MarkingKind::Lane)
    {
        return;
    }
    for &(i, _) in arms {
        if let Some(road) = &roads[i] {
            clip_dividers(
                &mut junction.markings,
                &road.surface,
                Frame::new(segments[i].line[0]).scale,
            );
        }
    }
}

/// Several one-way approaches can converge almost tangentially at a large
/// intersection. The wider road keeps a short cut even where its dividers
/// would cross the neighbouring approach. Include the trimmed part of that
/// approach in the mask so the divider cannot reappear inside the junction.
fn clip_approaches(
    arms: &[(usize, usize)],
    segments: &[RoadSegment<'_>],
    ends: &Ends,
    roads: &mut [Option<StreetShapes>],
    junctions: &mut BTreeMap<i64, Junction>,
) {
    let flow = |i: usize, end| {
        let section = segments[i].section;
        section
            .oneway()
            .map(|d| (d == crate::Direction::Forward) == (end == 0))
    };
    for &(i, end) in arms {
        let s = &segments[i];
        if !s.section.parts.iter().any(|p| p.kind.travel()) {
            continue;
        }
        let mut mask = None;
        let mut bearing = None;
        for &(j, other) in arms {
            if i == j || s.section.structure.level() != segments[j].section.structure.level() {
                continue;
            }
            // A driveway can split a branch while it is still alongside
            // the other road. Its next junction can carry the same divider.
            let far = segments[j].nodes[1 - other];
            if segments[j]
                .section
                .parts
                .iter()
                .filter(|p| p.kind.travel())
                .nth(1)
                .is_none()
            {
                continue;
            }
            let angle = match (flow(i, end), flow(j, other)) {
                (Some(a), Some(b)) if a == b => 50_f64,
                (None, None) => continue,
                _ => 40.,
            };
            let direction = *bearing.get_or_insert_with(|| s.bearing(end));
            if (direction - segments[j].bearing(other)).cos() < angle.to_radians().cos() {
                continue;
            }
            let frame = Frame::new(s.line[0]);
            let area = mask.get_or_insert_with(|| {
                let mut axis = s.line.iter().map(|&p| frame.local(p)).collect::<Ring>();
                if end == 1 {
                    axis.reverse();
                }
                if let Some(next) = beyond(segments, ends, i, end) {
                    if next.at_start {
                        axis.extend(next.line.iter().skip(1).map(|&p| frame.local(p)));
                    } else {
                        axis.extend(next.line.iter().rev().skip(1).map(|&p| frame.local(p)));
                    }
                }
                // Only the approach near this node can share the junction.
                let axis = crate::junction::stretch(&axis, 0., 80.);
                let [left, right] = crate::junction::extents(s.section, end == 0).1;
                // Allow for the 25 cm centre-line simplification before offsetting.
                crate::offset::Side::new(&axis, left + 0.25)
                    .band(&crate::offset::Side::new(&axis, -right - 0.25))
                    .into_iter()
                    .map(|p| p.iter().map(|line| frame.line(line)).collect())
                    .collect::<Vec<Polygon>>()
            });
            if let Some(road) = &mut roads[j] {
                clip_dividers(&mut road.markings, area, frame.scale);
            }
            if let Some((k, _)) = continuation(segments, ends, j, other)
                && let Some(road) = &mut roads[k]
            {
                clip_dividers(&mut road.markings, area, frame.scale);
            }
            if let Some(junction) = junctions.get_mut(&far) {
                clip_dividers(&mut junction.markings, area, frame.scale);
            }
        }
    }
}

fn clip_dividers(markings: &mut Vec<(crate::MarkingKind, Ring)>, mask: &[Polygon], scale: f64) {
    if mask.is_empty() {
        return;
    }
    let rule = ClipRule {
        invert: true,
        boundary_included: false,
    };
    // The two cuts meet at an angle and can leave an isolated
    // fleck at the near end. Ignore fragments under 25 cm.
    let minimum = 0.25 / scale;
    *markings = std::mem::take(markings)
        .into_iter()
        .flat_map(|(kind, line)| {
            if kind == crate::MarkingKind::Lane {
                line.clip_by(&mask, FillRule::NonZero, rule)
                    .into_iter()
                    .filter(|p| line_length(p) >= minimum)
                    .map(|p| (kind, p))
                    .collect()
            } else {
                vec![(kind, line)]
            }
        })
        .collect();
}

/// The segments with the axes that moved aside for a median.
fn with_lines<'a, 'b>(
    segments: &'b [RoadSegment<'a>],
    lines: &'a BTreeMap<usize, Ring>,
) -> Cow<'b, [RoadSegment<'a>]> {
    let mut result = Cow::Borrowed(segments);
    for (&i, line) in lines {
        result.to_mut()[i].line = line;
    }
    result
}

/// A crossing is found by its node on the road. Where the road moved aside for a
/// median, the node has to move with it, or the stripes would disappear.
fn follow<'a>(
    crossings: &'a [Crossing],
    segments: &[RoadSegment<'_>],
    lines: &BTreeMap<usize, Ring>,
) -> Cow<'a, [Crossing]> {
    if lines.is_empty() {
        return Cow::Borrowed(crossings);
    }
    let mut result = Cow::Borrowed(crossings);
    for (i, crossing) in crossings.iter().enumerate() {
        let Some(at) = crossing.at else { continue };
        let frame = Frame::new(at);
        let bounds = Bounds::new(&[at], 0.1 / frame.scale);
        let local = |line: &[WorldPoint]| line.iter().map(|&p| frame.local(p)).collect::<Ring>();
        let mut moved = None;
        let mut fixed = false;
        for (index, road) in segments.iter().enumerate() {
            if crossing.structure.level() != road.section.structure.level()
                || !bounds.meets(road.line)
                // The path over the crossing shares its node, but never moves.
                || !road.section.parts.iter().any(|p| p.kind.travel())
            {
                continue;
            }
            let old = local(road.line);
            let (off, along) = project(&old, [0., 0.]);
            if off > 0.05 {
                continue;
            }
            let Some(line) = lines.get(&index) else {
                // Another road still runs through the node, as at the fork itself.
                fixed = true;
                break;
            };
            // Two pieces of a moved road still share their end, so keep a node there on it.
            let new = local(line);
            let point = if along < 0.05 {
                new[0]
            } else if along > line_length(&old) - 0.05 {
                new[new.len() - 1]
            } else {
                let (_, along) = project(&new, [0., 0.]);
                sample(&new, along).0
            };
            moved.get_or_insert(frame.world(point));
        }
        if !fixed && moved.is_some() {
            result.to_mut()[i].at = moved;
        }
    }
    result
}

/// The road that goes straight on from the far end of a segment too short for the corners
/// at its near `end`. Longer segments hold their corners themselves.
fn beyond<'a>(
    segments: &[RoadSegment<'a>],
    ends: &Ends,
    index: usize,
    end: usize,
) -> Option<Beyond<'a>> {
    continuation(segments, ends, index, end).map(|(i, at)| Beyond {
        line: segments[i].line,
        section: segments[i].section,
        at_start: at == 0,
    })
}

fn continuation(
    segments: &[RoadSegment<'_>],
    ends: &Ends,
    index: usize,
    end: usize,
) -> Option<(usize, usize)> {
    const SHORT: f64 = 40.;
    let road = &segments[index];
    let far = 1 - end;
    let frame = Frame::new(road.line[0]);
    let line = road.line.iter().map(|&p| frame.local(p)).collect::<Ring>();
    if line_length(&line) > SHORT {
        return None;
    }
    let back = road.bearing(far);
    let bend = |angle: f64| {
        ((angle - back).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI).abs()
    };
    ends.get(&road.nodes[far])?
        .iter()
        .filter(|&&(i, _)| {
            i != index
                && segments[i].section.structure.level() == road.section.structure.level()
                && segments[i].section.parts.iter().any(|p| p.kind.travel())
        })
        .map(|&(i, at)| (bend(segments[i].bearing(at)), i, at))
        .filter(|&(bend, ..)| bend <= 35_f64.to_radians())
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, i, at)| (i, at))
}

/// A corner that reaches past a short road covers that road's sidewalk, and the next
/// junction's. Asphalt wins.
fn clip_sidewalks(
    segments: &[RoadSegment<'_>],
    ends: &Ends,
    roads: &mut [Option<StreetShapes>],
    junctions: &mut BTreeMap<i64, Junction>,
) {
    let wide = junctions
        .iter()
        .filter(|(_, j)| j.overflows)
        .map(|(&node, _)| node)
        .collect::<Vec<_>>();
    for node in wide {
        let asphalt = junctions[&node].carriageway.clone();
        // The arms, and the roads and junctions at their far ends.
        let arms = &ends[&node];
        let far = arms
            .iter()
            .map(|&(i, end)| segments[i].nodes[1 - end])
            .filter(|&n| n != node)
            .collect::<Vec<_>>();
        let near = arms
            .iter()
            .chain(far.iter().filter_map(|n| ends.get(n)).flatten())
            .map(|&(i, _)| i)
            .collect::<std::collections::BTreeSet<_>>();
        for i in near {
            let Some(shapes) = &mut roads[i] else {
                continue;
            };
            for (part, strip) in segments[i].section.parts.iter().zip(&mut shapes.parts) {
                if part.kind == crate::PartKind::Sidewalk {
                    subtract(strip, &asphalt);
                }
            }
        }
        for n in far {
            let Some(other) = junctions.get_mut(&n) else {
                continue;
            };
            subtract(&mut other.sidewalk, &asphalt);
            let other = other.carriageway.clone();
            if let Some(j) = junctions.get_mut(&node) {
                subtract(&mut j.sidewalk, &other);
            }
        }
    }
}

fn subtract(areas: &mut Vec<Polygon>, mask: &[Polygon]) {
    let Some(origin) = areas.first().and_then(|p| p.first()?.first().copied()) else {
        return;
    };
    let frame = Frame::new(origin);
    let local = |areas: &[Polygon]| {
        areas
            .iter()
            .map(|p| {
                p.iter()
                    .map(|r| r.iter().map(|&p| frame.local(p)).collect::<Ring>())
                    .collect::<Polygon>()
            })
            .collect::<Vec<_>>()
    };
    let mut result = local(areas).overlay(&local(mask), OverlayRule::Difference, FillRule::NonZero);
    for ring in result.iter_mut().flatten() {
        *ring = frame.line(ring);
    }
    *areas = result;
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
