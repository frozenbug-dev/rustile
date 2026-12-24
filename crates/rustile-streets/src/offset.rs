//! Parallel lines and flat-ended strips in local metres, with positive offsets to the left.

use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{simplify::SimplifyShape, single::SingleFloatOverlay},
};
use rustile_geom::{Polygon, Ring, polygons_area};

type Point = [f64; 2];

fn add(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1]]
}

fn scale(a: Point, k: f64) -> Point {
    [a[0] * k, a[1] * k]
}

fn normal(a: Point, b: Point) -> Point {
    let (x, y) = (b[0] - a[0], b[1] - a[1]);
    scale([-y, x], 1.0 / x.hypot(y))
}

fn cross(a: Point, b: Point) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

/// A new segment can cross several earlier offsets on a tight inside bend.
/// Cut the loop at the first crossing along the existing edge. Intersect finite
/// segments so a near reversal never sends a marking far beyond the road.
fn join_inner(edge: &mut Ring, start: Point, end: Point) {
    let v = add(end, scale(start, -1.0));
    for (i, pair) in edge.windows(2).enumerate() {
        let u = add(pair[1], scale(pair[0], -1.0));
        let det = cross(u, v);
        if det == 0.0 {
            continue;
        }
        let delta = add(start, scale(pair[0], -1.0));
        let t = cross(delta, v) / det;
        let s = cross(delta, u) / det;
        if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&s) {
            let hit = add(pair[0], scale(u, t));
            edge.truncate(i + 1);
            edge.push(hit);
            return;
        }
    }
    edge.push(start);
}

/// The line at `offset` from `line`, without the area in between. Adjacent points
/// must be distinct.
pub(super) fn parallel(line: &[Point], offset: f64) -> Ring {
    trace(line, offset, |_| {})
}

/// Follows `line` at `offset` and hands out the pieces of the area it sweeps.
fn trace(line: &[Point], offset: f64, mut piece: impl FnMut(Ring)) -> Ring {
    if offset == 0.0 {
        return line.to_vec();
    }
    let mut edge = Vec::new();
    let mut previous = None;
    for pair in line.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let n = normal(a, b);
        let start = add(a, scale(n, offset));
        let end = add(b, scale(n, offset));
        piece(vec![a, b, end, start]);
        if let Some(prev) = previous {
            let sum = add(prev, n);
            let denom = sum[0] * sum[0] + sum[1] * sum[1];
            if cross(prev, n) * offset >= 0.0 {
                join_inner(&mut edge, start, end);
            } else {
                let before = edge.pop().unwrap();
                // The mitre length in units of strip width is 2 / |prev + n|.
                // Wind the join like the rectangles so overlaps stay filled.
                if denom >= 4.0 / 9.0 {
                    let tip = add(a, scale(sum, 2.0 * offset / denom));
                    piece(vec![a, start, tip, before]);
                    edge.push(tip);
                } else {
                    piece(vec![a, start, before]);
                    edge.extend([before, start]);
                }
            }
        } else {
            edge.push(start);
        }
        edge.push(end);
        previous = Some(n);
    }
    edge.dedup();
    edge
}

/// The edge follows the way. The area extends from the way to the edge.
pub(super) struct Side {
    pub edge: Ring,
    area: Vec<Polygon>,
    offset: f64,
}

impl Side {
    /// Adjacent points must be distinct. Each piece contributes a rectangle. Overlaps
    /// on the inside of a bend fill once, even when a short piece is swallowed whole.
    pub(super) fn new(line: &[Point], offset: f64) -> Self {
        let mut pieces = Vec::new();
        let edge = trace(line, offset, |piece| pieces.push(piece));
        Self {
            edge,
            area: if pieces.is_empty() {
                Vec::new()
            } else {
                pieces.simplify_shape(FillRule::NonZero)
            },
            offset,
        }
    }

    /// Directly join adjacent edges at their ends. Subtracting separately rounded
    /// buffers can leave sub-millimetre spikes reaching back to the center line,
    /// which can expand into triangles when quantized to z15.
    pub(super) fn band(&self, right: &Self) -> Vec<Polygon> {
        let mut ring = self.edge.clone();
        ring.extend(right.edge.iter().rev());
        let direct = ring.simplify_shape(FillRule::NonZero);
        let mut buffered = self.sided_band(right);
        // Tight bends can swallow part of an offset. In that case the joined
        // edges cut off a corner and the single-sided buffers preserve it.
        if (polygons_area(&direct) - polygons_area(&buffered)).abs() < 0.001 {
            direct
        } else {
            for ring in buffered.iter_mut().flatten() {
                remove_spikes(ring);
            }
            buffered.retain(|p| p[0].len() >= 3);
            buffered
        }
    }

    fn sided_band(&self, right: &Self) -> Vec<Polygon> {
        if self.offset == 0.0 {
            return right.area.clone();
        }
        if right.offset == 0.0 {
            return self.area.clone();
        }
        if right.offset > 0.0 {
            self.area
                .overlay(&right.area, OverlayRule::Difference, FillRule::NonZero)
        } else if self.offset < 0.0 {
            right
                .area
                .overlay(&self.area, OverlayRule::Difference, FillRule::NonZero)
        } else {
            self.area
                .overlay(&right.area, OverlayRule::Union, FillRule::NonZero)
        }
    }
}

/// A difference of two buffers can run out and back along the same end
/// cap. Remove sub-millimetre slivers before rounding creates a triangle.
pub(super) fn remove_spikes(ring: &mut Ring) {
    let mut i = 0;
    while i < ring.len() && ring.len() >= 3 {
        let tip = ring[i];
        let a = add(ring[(i + ring.len() - 1) % ring.len()], scale(tip, -1.));
        let b = add(ring[(i + 1) % ring.len()], scale(tip, -1.));
        let length = a[0].hypot(a[1]).max(b[0].hypot(b[1]));
        if a[0] * b[0] + a[1] * b[1] > 0. && cross(a, b).abs() < 0.001 * length {
            ring.remove(i);
            i = i.saturating_sub(1);
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_a_retraced_cap_but_preserves_the_strip() {
        let mut ring = vec![[0., 0.], [6., 0.], [6., 6.], [6.00001, 1.5], [0., 1.5]];
        remove_spikes(&mut ring);
        assert_eq!(ring, [[0., 0.], [6., 0.], [6.00001, 1.5], [0., 1.5]]);
    }
}
