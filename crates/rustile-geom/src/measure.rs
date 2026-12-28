//! Lengths, areas, containment and label points.

use rustile_core::WorldPoint;

use crate::Polygon;

/// Length of the world (equator) in Web Mercator meters.
pub const WORLD_METERS: f64 = 40_075_016.685_578_49;

/// Signed shoelace area of a ring (positive when clockwise in y-down space).
#[must_use]
pub fn ring_signed_area(ring: &[WorldPoint]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum / 2.0
}

/// Area of polygons (exteriors minus holes) in world units squared.
#[must_use]
pub fn polygons_area(polygons: &[Polygon]) -> f64 {
    polygons
        .iter()
        .map(|rings| {
            let mut rings = rings.iter().map(|r| ring_signed_area(r).abs());
            let exterior = rings.next().unwrap_or(0.0);
            (exterior - rings.sum::<f64>()).max(0.0)
        })
        .sum()
}

/// Length of a line in world units.
#[must_use]
pub fn line_length(line: &[WorldPoint]) -> f64 {
    line.windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum()
}

/// The point halfway along a line (for its label).
#[must_use]
pub fn line_middle(line: &[WorldPoint]) -> Option<WorldPoint> {
    let mut left = line_length(line) / 2.0;
    for w in line.windows(2) {
        let length = line_length(w);
        if length > 0.0 && left <= length {
            let t = left / length;
            return Some([
                w[0][0] + (w[1][0] - w[0][0]) * t,
                w[0][1] + (w[1][1] - w[0][1]) * t,
            ]);
        }
        left -= length;
    }
    line.last().copied()
}

pub(crate) fn px_length(line: &[[f64; 2]]) -> f64 {
    line_length(line)
}

pub(crate) fn px_area(rings: &[Vec<[f64; 2]>]) -> f64 {
    let mut rings = rings.iter().map(|r| ring_signed_area(r).abs());
    let exterior = rings.next().unwrap_or(0.0);
    (exterior - rings.sum::<f64>()).max(0.0)
}

/// Even–odd point-in-ring test.
#[must_use]
pub fn point_in_ring(p: WorldPoint, ring: &[WorldPoint]) -> bool {
    let mut inside = false;
    let n = ring.len();
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// A point guaranteed to be inside the largest polygon (for labels and POIs of areas).
///
/// Casts a horizontal line through the middle of the polygon's bounding box and takes the
/// middle of the widest interval inside it.
#[must_use]
pub fn point_on_surface(polygons: &[Polygon]) -> Option<WorldPoint> {
    let rings = polygons.iter().max_by(|a, b| {
        let area = |p: &Polygon| p.first().map_or(0.0, |r| ring_signed_area(r).abs());
        area(a).total_cmp(&area(b))
    })?;
    let exterior = rings.first().filter(|r| r.len() >= 3)?;
    let (min_y, max_y) = exterior
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
            (lo.min(p[1]), hi.max(p[1]))
        });
    let y = f64::midpoint(min_y, max_y);
    let mut xs = Vec::new();
    for ring in rings {
        let n = ring.len();
        for i in 0..n {
            let (a, b) = (ring[i], ring[(i + 1) % n]);
            if (a[1] > y) != (b[1] > y) {
                xs.push(a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]));
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    let (pairs, _) = xs.as_chunks::<2>();
    let best = pairs
        .iter()
        .max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])));
    Some(best.map_or(exterior[0], |pair| [f64::midpoint(pair[0], pair[1]), y]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_middle_is_halfway_along() {
        let line = [[0.0, 0.0], [0.0, 0.0], [2.0, 0.0], [2.0, 6.0]];
        assert_eq!(line_middle(&line), Some([2.0, 2.0]));
        assert_eq!(line_middle(&line[..2]), Some([0.0, 0.0]));
        assert_eq!(line_middle(&[]), None);
    }

    #[test]
    fn area_subtracts_holes() {
        let outer = vec![[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]];
        let hole = vec![[1.0, 1.0], [2.0, 1.0], [2.0, 2.0], [1.0, 2.0]];
        assert!((polygons_area(&[vec![outer, hole]]) - 15.0).abs() < 1e-12);
    }

    #[test]
    fn point_on_surface_avoids_holes() {
        // A ring with a hole in its middle: the label point must not fall into the hole.
        let outer = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let hole = vec![[2.0, 2.0], [8.0, 2.0], [8.0, 8.0], [2.0, 8.0]];
        let p = point_on_surface(&[vec![outer.clone(), hole.clone()]]).unwrap();
        assert!(
            point_in_ring(p, &outer) && !point_in_ring(p, &hole),
            "{p:?}"
        );
    }

    #[test]
    fn point_on_surface_of_c_shape_is_inside() {
        let c = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 2.0],
            [2.0, 2.0],
            [2.0, 8.0],
            [10.0, 8.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        let p = point_on_surface(&[vec![c.clone()]]).unwrap();
        assert!(point_in_ring(p, &c), "{p:?}");
    }
}
