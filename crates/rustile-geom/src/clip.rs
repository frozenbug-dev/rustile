//! Clipping against an axis-aligned rectangle `[min_x, min_y, max_x, max_y]`.

type Pt = [f64; 2];

/// Clips a polyline, returning the parts inside `rect`.
#[must_use]
pub fn clip_line(points: &[Pt], rect: [f64; 4]) -> Vec<Vec<Pt>> {
    let mut parts = Vec::new();
    let mut current: Vec<Pt> = Vec::new();
    for segment in points.windows(2) {
        match clip_segment(segment[0], segment[1], rect) {
            None => flush(&mut parts, &mut current),
            Some((a, b, start_inside, end_inside)) => {
                if !start_inside {
                    flush(&mut parts, &mut current);
                }
                if current.is_empty() {
                    current.push(a);
                }
                current.push(b);
                if !end_inside {
                    flush(&mut parts, &mut current);
                }
            }
        }
    }
    flush(&mut parts, &mut current);
    parts
}

fn flush(parts: &mut Vec<Vec<Pt>>, current: &mut Vec<Pt>) {
    if current.len() >= 2 {
        parts.push(std::mem::take(current));
    } else {
        current.clear();
    }
}

/// Liang–Barsky. Returns the clipped segment and whether each end was kept unchanged.
fn clip_segment(a: Pt, b: Pt, [x0, y0, x1, y1]: [f64; 4]) -> Option<(Pt, Pt, bool, bool)> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for (p, q) in [
        (-dx, a[0] - x0),
        (dx, x1 - a[0]),
        (-dy, a[1] - y0),
        (dy, y1 - a[1]),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                t0 = t0.max(r);
            } else {
                if r < t0 {
                    return None;
                }
                t1 = t1.min(r);
            }
        }
    }
    let at = |t: f64| [a[0] + t * dx, a[1] + t * dy];
    let start = if t0 > 0.0 { at(t0) } else { a };
    let end = if t1 < 1.0 { at(t1) } else { b };
    Some((start, end, t0 <= 0.0, t1 >= 1.0))
}

/// Clips a polygon ring (Sutherland–Hodgman). Where the rectangle cuts the polygon into several
/// parts, the result is one ring joining them with zero-width edges along the border; points
/// added on the border lie exactly on it.
#[must_use]
pub fn clip_ring(ring: &[Pt], [x0, y0, x1, y1]: [f64; 4]) -> Vec<Pt> {
    let mut out = ring.to_vec();
    let edges: [(usize, f64, bool); 4] =
        [(0, x0, false), (0, x1, true), (1, y0, false), (1, y1, true)];
    for (axis, value, is_max) in edges {
        if out.is_empty() {
            break;
        }
        let inside = |p: &Pt| {
            if is_max {
                p[axis] <= value
            } else {
                p[axis] >= value
            }
        };
        let input = std::mem::take(&mut out);
        let mut prev = *input.last().expect("non-empty");
        for &cur in &input {
            let (cur_in, prev_in) = (inside(&cur), inside(&prev));
            if cur_in != prev_in {
                let t = (value - prev[axis]) / (cur[axis] - prev[axis]);
                let mut p = [
                    prev[0] + t * (cur[0] - prev[0]),
                    prev[1] + t * (cur[1] - prev[1]),
                ];
                // Exactly on the border, so that edges along it can be recognized later.
                p[axis] = value;
                out.push(p);
            }
            if cur_in {
                out.push(cur);
            }
            prev = cur;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: [f64; 4] = [0.0, 0.0, 10.0, 10.0];

    #[test]
    fn line_leaving_and_reentering_gives_two_parts() {
        let line = [[1.0, 5.0], [15.0, 5.0], [15.0, 8.0], [5.0, 8.0]];
        let parts = clip_line(&line, RECT);
        assert_eq!(
            parts,
            vec![vec![[1.0, 5.0], [10.0, 5.0]], vec![[10.0, 8.0], [5.0, 8.0]]]
        );
    }

    #[test]
    fn ring_fully_outside_is_empty() {
        let ring = [[20.0, 20.0], [30.0, 20.0], [30.0, 30.0]];
        assert_eq!(clip_ring(&ring, RECT), [] as [[f64; 2]; 0]);
    }

    #[test]
    fn ring_covering_rect_becomes_rect() {
        let ring = [[-5.0, -5.0], [15.0, -5.0], [15.0, 15.0], [-5.0, 15.0]];
        let clipped = clip_ring(&ring, RECT);
        assert_eq!(clipped.len(), 4);
        for p in clipped {
            assert!(
                p.iter()
                    .all(|&v| [0.0, 10.0].iter().any(|e| (v - e).abs() < f64::EPSILON))
            );
        }
    }
}
