//! Projection, simplification, clipping and quantization.
//!
//! Input geometry is in normalized Web Mercator ([`WorldPoint`]). [`render`] cuts it into the
//! tiles of one zoom level and quantizes it to tile coordinates.

mod clip;
mod simplify;

use rustile_core::{TileCoord, TileGeom, WorldPoint};

pub use clip::{clip_line, clip_ring};
pub use simplify::simplify;

/// Geometry of a source feature in world space.
#[derive(Debug, Clone)]
pub enum WorldGeom {
    Point(WorldPoint),
    Line(Vec<WorldPoint>),
    /// Exterior ring first, then holes. Rings may be open or closed.
    Polygon(Vec<Vec<WorldPoint>>),
}

/// How to cut a geometry into tiles.
#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub extent: u32,
    /// Extra space around each tile, in tile units, so strokes and labels are not cut at edges.
    pub buffer: f64,
    /// Douglas–Peucker tolerance in tile units (`0.0` disables simplification).
    pub tolerance: f64,
}

type Pt = [f64; 2];

/// Cuts `geom` into the tiles of zoom `z` that it touches and calls `emit` for each piece.
pub fn render(
    geom: &WorldGeom,
    z: u8,
    opts: &RenderOptions,
    mut emit: impl FnMut(TileCoord, TileGeom),
) {
    let extent = f64::from(opts.extent);
    let scale = f64::from(1u32 << z) * extent;
    let to_px = |p: &WorldPoint| [p[0] * scale, p[1] * scale];
    let max_tile = (1u32 << z) - 1;
    let tile_range = |min: f64, max: f64| {
        let lo = ((min - opts.buffer) / extent).floor().max(0.0) as u32;
        let hi = (((max + opts.buffer) / extent).floor().max(0.0) as u32).min(max_tile);
        lo..=hi
    };

    match geom {
        WorldGeom::Point(p) => {
            let [x, y] = to_px(p);
            for tx in tile_range(x, x) {
                for ty in tile_range(y, y) {
                    let local = quantize([x, y], tx, ty, extent);
                    emit(TileCoord::new(z, tx, ty), TileGeom::Points(vec![local]));
                }
            }
        }
        WorldGeom::Line(points) => {
            let px: Vec<Pt> = points.iter().map(to_px).collect();
            let px = simplify(&px, opts.tolerance);
            if px.len() < 2 {
                return;
            }
            let (min, max) = bbox(&px);
            for tx in tile_range(min[0], max[0]) {
                for ty in tile_range(min[1], max[1]) {
                    let rect = tile_rect(tx, ty, extent, opts.buffer);
                    let lines: Vec<Vec<[i32; 2]>> = clip_line(&px, rect)
                        .into_iter()
                        .map(|part| quantize_path(&part, tx, ty, extent))
                        .filter(|part| part.len() >= 2)
                        .collect();
                    if !lines.is_empty() {
                        emit(TileCoord::new(z, tx, ty), TileGeom::Lines(lines));
                    }
                }
            }
        }
        WorldGeom::Polygon(rings) => {
            let rings: Vec<Vec<Pt>> = rings
                .iter()
                .map(|ring| {
                    let px: Vec<Pt> = ring.iter().map(to_px).collect();
                    simplify(&px, opts.tolerance)
                })
                .collect();
            let Some(exterior) = rings.first().filter(|r| r.len() >= 3) else {
                return;
            };
            let (min, max) = bbox(exterior);
            for tx in tile_range(min[0], max[0]) {
                for ty in tile_range(min[1], max[1]) {
                    let rect = tile_rect(tx, ty, extent, opts.buffer);
                    if let Some(polygon) = clip_polygon(&rings, rect, tx, ty, extent) {
                        emit(TileCoord::new(z, tx, ty), TileGeom::Polygon(polygon));
                    }
                }
            }
        }
    }
}

fn clip_polygon(
    rings: &[Vec<Pt>],
    rect: [f64; 4],
    tx: u32,
    ty: u32,
    extent: f64,
) -> Option<Vec<Vec<[i32; 2]>>> {
    let mut out = Vec::with_capacity(rings.len());
    for (i, ring) in rings.iter().enumerate() {
        let clipped = clip_ring(ring, rect);
        let mut q = quantize_path(&clipped, tx, ty, extent);
        if q.len() > 1 && q.first() == q.last() {
            q.pop();
        }
        if q.len() < 3 {
            if i == 0 {
                return None;
            }
            continue;
        }
        let area = signed_area(&q);
        if area == 0 {
            if i == 0 {
                return None;
            }
            continue;
        }
        // Exterior clockwise in y-down space (positive shoelace area), holes the other way.
        if (i == 0) != (area > 0) {
            q.reverse();
        }
        out.push(q);
    }
    Some(out)
}

fn signed_area(ring: &[[i32; 2]]) -> i64 {
    let mut sum = 0i64;
    for (i, a) in ring.iter().enumerate() {
        let b = ring[(i + 1) % ring.len()];
        sum += i64::from(a[0]) * i64::from(b[1]) - i64::from(b[0]) * i64::from(a[1]);
    }
    sum
}

fn tile_rect(tx: u32, ty: u32, extent: f64, buffer: f64) -> [f64; 4] {
    let x0 = f64::from(tx) * extent;
    let y0 = f64::from(ty) * extent;
    [
        x0 - buffer,
        y0 - buffer,
        x0 + extent + buffer,
        y0 + extent + buffer,
    ]
}

fn quantize(p: Pt, tx: u32, ty: u32, extent: f64) -> [i32; 2] {
    [
        (p[0] - f64::from(tx) * extent).round() as i32,
        (p[1] - f64::from(ty) * extent).round() as i32,
    ]
}

/// Quantizes a path, dropping consecutive duplicate points.
fn quantize_path(path: &[Pt], tx: u32, ty: u32, extent: f64) -> Vec<[i32; 2]> {
    let mut out: Vec<[i32; 2]> = Vec::with_capacity(path.len());
    for &p in path {
        let q = quantize(p, tx, ty, extent);
        if out.last() != Some(&q) {
            out.push(q);
        }
    }
    out
}

fn bbox(points: &[Pt]) -> (Pt, Pt) {
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for p in points {
        min = [min[0].min(p[0]), min[1].min(p[1])];
        max = [max[0].max(p[0]), max[1].max(p[1])];
    }
    (min, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTS: RenderOptions = RenderOptions {
        extent: 4096,
        buffer: 64.0,
        tolerance: 0.0,
    };

    #[test]
    fn point_lands_in_one_tile() {
        let mut out = Vec::new();
        render(&WorldGeom::Point([0.25, 0.75]), 1, &OPTS, |t, g| {
            out.push((t, g));
        });
        assert_eq!(
            out,
            vec![(
                TileCoord::new(1, 0, 1),
                TileGeom::Points(vec![[2048, 2048]])
            )]
        );
    }

    #[test]
    fn point_on_corner_lands_in_four_buffers() {
        let mut out = Vec::new();
        render(&WorldGeom::Point([0.5, 0.5]), 1, &OPTS, |t, g| {
            out.push((t, g));
        });
        assert_eq!(out.len(), 4);
        assert!(out.contains(&(TileCoord::new(1, 1, 1), TileGeom::Points(vec![[0, 0]]))));
        assert!(out.contains(&(
            TileCoord::new(1, 0, 0),
            TileGeom::Points(vec![[4096, 4096]])
        )));
    }

    #[test]
    fn line_is_split_across_tiles() {
        let mut out = Vec::new();
        let line = WorldGeom::Line(vec![[0.1, 0.25], [0.9, 0.25]]);
        render(&line, 1, &OPTS, |t, g| out.push((t, g)));
        let tiles: Vec<_> = out.iter().map(|(t, _)| (t.x, t.y)).collect();
        assert_eq!(tiles, vec![(0, 0), (1, 0)]);
        let TileGeom::Lines(lines) = &out[0].1 else {
            panic!("expected lines")
        };
        assert_eq!(lines[0], vec![[819, 2048], [4160, 2048]]);
    }

    #[test]
    fn polygon_is_clipped_and_wound_clockwise() {
        let mut out = Vec::new();
        // Counter-clockwise square (in y-down space) crossing the z1 tile border.
        let square = vec![[0.4, 0.1], [0.4, 0.2], [0.6, 0.2], [0.6, 0.1]];
        render(&WorldGeom::Polygon(vec![square]), 1, &OPTS, |t, g| {
            out.push((t, g));
        });
        assert_eq!(out.len(), 2);
        for (_, g) in &out {
            let TileGeom::Polygon(rings) = g else {
                panic!("expected polygon")
            };
            assert!(signed_area(&rings[0]) > 0);
        }
    }
}
