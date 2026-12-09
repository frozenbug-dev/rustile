//! Multipolygon assembly: member ways → rings → polygons with holes.
//!
//! Roles are not trusted: rings are nested by containment, so even-depth rings become exteriors
//! and odd-depth rings become holes of their smallest container.

use std::collections::HashMap;

use rustile_core::WorldPoint;
use rustile_geom::{Polygon, point_in_ring, ring_signed_area};

/// A member way with its end node ids (for joining) and resolved coordinates.
#[derive(Debug, Clone)]
pub struct MemberWay {
    pub first: i64,
    pub last: i64,
    pub coords: Vec<WorldPoint>,
}

/// Builds polygons from member ways. Rings that cannot be closed are dropped.
#[must_use]
pub fn assemble_multipolygon(ways: &[&MemberWay]) -> Vec<Polygon> {
    let rings = join_rings(ways);
    nest(rings)
}

fn join_rings(ways: &[&MemberWay]) -> Vec<Vec<WorldPoint>> {
    let mut rings = Vec::new();
    let mut open: Vec<&MemberWay> = Vec::new();
    for way in ways {
        if way.coords.len() < 2 {
            continue;
        }
        if way.first == way.last {
            if way.coords.len() >= 4 {
                rings.push(way.coords.clone());
            }
        } else {
            open.push(way);
        }
    }

    // Endpoint node id → indices of open ways touching it.
    let mut by_end: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, way) in open.iter().enumerate() {
        by_end.entry(way.first).or_default().push(i);
        by_end.entry(way.last).or_default().push(i);
    }
    let mut used = vec![false; open.len()];
    for start in 0..open.len() {
        if used[start] {
            continue;
        }
        used[start] = true;
        let first = open[start].first;
        let mut end = open[start].last;
        let mut coords = open[start].coords.clone();
        while end != first {
            let next = by_end
                .get(&end)
                .and_then(|candidates| candidates.iter().copied().find(|&i| !used[i]));
            let Some(i) = next else {
                break;
            };
            used[i] = true;
            let way = open[i];
            if way.first == end {
                coords.extend_from_slice(&way.coords[1..]);
                end = way.last;
            } else {
                coords.extend(way.coords.iter().rev().skip(1));
                end = way.first;
            }
        }
        if end == first && coords.len() >= 4 {
            rings.push(coords);
        }
    }
    rings
}

fn nest(mut rings: Vec<Vec<WorldPoint>>) -> Vec<Polygon> {
    rings.sort_by(|a, b| {
        ring_signed_area(b)
            .abs()
            .total_cmp(&ring_signed_area(a).abs())
    });
    let bboxes: Vec<[f64; 4]> = rings.iter().map(|r| bbox(r)).collect();
    // For each ring: its depth and, for holes, the polygon index of its exterior.
    let mut depth = vec![0usize; rings.len()];
    let mut polygon_of = vec![usize::MAX; rings.len()];
    let mut polygons: Vec<Polygon> = Vec::new();
    for i in 0..rings.len() {
        let probe = rings[i][0];
        let parent = (0..i)
            .rev()
            .find(|&j| contains_bbox(bboxes[j], bboxes[i]) && point_in_ring(probe, &rings[j]));
        depth[i] = parent.map_or(0, |j| depth[j] + 1);
        if depth[i].is_multiple_of(2) {
            polygon_of[i] = polygons.len();
            polygons.push(vec![rings[i].clone()]);
        } else if let Some(j) = parent {
            polygons[polygon_of[j]].push(rings[i].clone());
        }
    }
    polygons
}

fn bbox(ring: &[WorldPoint]) -> [f64; 4] {
    ring.iter().fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |b, p| {
            [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ]
        },
    )
}

fn contains_bbox(outer: [f64; 4], inner: [f64; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn way(first: i64, last: i64, coords: &[[f64; 2]]) -> MemberWay {
        MemberWay {
            first,
            last,
            coords: coords.to_vec(),
        }
    }

    #[test]
    fn joins_open_ways_into_a_ring_and_nests_holes() {
        // Outer square from two halves (one reversed), plus a closed inner ring.
        let a = way(1, 3, &[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]]);
        let b = way(1, 3, &[[0.0, 0.0], [0.0, 10.0], [10.0, 10.0]]);
        let hole = way(9, 9, &[[2.0, 2.0], [4.0, 2.0], [4.0, 4.0], [2.0, 2.0]]);
        // An island inside the hole is a separate polygon.
        let island = way(7, 7, &[[2.5, 2.5], [3.5, 2.5], [3.5, 3.5], [2.5, 2.5]]);
        let polygons = assemble_multipolygon(&[&a, &hole, &b, &island]);
        assert_eq!(polygons.len(), 2);
        assert_eq!(polygons[0].len(), 2, "outer with one hole");
        assert_eq!(polygons[0][0].len(), 5);
        assert_eq!(polygons[1].len(), 1, "island");
    }

    #[test]
    fn unclosed_rings_are_dropped() {
        let a = way(1, 2, &[[0.0, 0.0], [10.0, 0.0]]);
        let b = way(2, 3, &[[10.0, 0.0], [10.0, 10.0]]);
        assert_eq!(assemble_multipolygon(&[&a, &b]).len(), 0);
    }
}
