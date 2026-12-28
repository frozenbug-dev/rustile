//! Projection, simplification, clipping and quantization.
//!
//! Input geometry is in normalized Web Mercator ([`WorldPoint`]). [`render`] cuts it into the
//! tiles of one zoom level and quantizes it to tile coordinates.

mod clip;
mod mask;
mod measure;
mod merge;
mod simplify;

use rustile_core::{TileCoord, TileGeom, WorldPoint};

pub use clip::{clip_line, clip_ring};
pub use mask::TileMask;
pub use measure::{
    WORLD_METERS, line_length, line_middle, point_in_ring, point_on_surface, polygons_area,
    ring_signed_area,
};
pub use merge::{drop_small_networks, merge_lines, simplify_polygons, union_polygons};
pub use simplify::simplify;

/// A ring of world points; may be open or closed.
pub type Ring = Vec<WorldPoint>;
/// A polygon: exterior ring first, then holes.
pub type Polygon = Vec<Ring>;

/// Geometry of a source feature in world space.
#[derive(Debug, Clone)]
pub enum WorldGeom {
    Point(WorldPoint),
    Line(Vec<WorldPoint>),
    Polygons(Vec<Polygon>),
}

/// How to cut a geometry into tiles.
#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub extent: u32,
    /// Extra space around each tile, in tile units, so strokes and labels are not cut at edges.
    pub buffer: f64,
    /// Douglas–Peucker tolerance in tile units (`0.0` disables simplification).
    pub tolerance: f64,
    /// Lines shorter, and polygons whose square root of area is smaller, than this (tile units)
    /// are dropped. `0.0` keeps everything.
    pub min_size: f64,
}

type Pt = [f64; 2];
type Parts = Vec<Vec<Pt>>;

/// An inclusive range of tiles `x0..=x1`, `y0..=y1` at one zoom.
#[derive(Debug, Clone, Copy)]
struct Range {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl Range {
    fn rect(self, extent: f64, buffer: f64) -> [f64; 4] {
        [
            f64::from(self.x0) * extent - buffer,
            f64::from(self.y0) * extent - buffer,
            f64::from(self.x1 + 1) * extent + buffer,
            f64::from(self.y1 + 1) * extent + buffer,
        ]
    }

    /// Splits along the longer side, or returns `None` for a single tile.
    fn split(self) -> Option<(Self, Self)> {
        if self.x1 - self.x0 >= self.y1 - self.y0 {
            if self.x0 == self.x1 {
                return None;
            }
            let mid = self.x0 + (self.x1 - self.x0) / 2;
            Some((
                Self { x1: mid, ..self },
                Self {
                    x0: mid + 1,
                    ..self
                },
            ))
        } else {
            let mid = self.y0 + (self.y1 - self.y0) / 2;
            Some((
                Self { y1: mid, ..self },
                Self {
                    y0: mid + 1,
                    ..self
                },
            ))
        }
    }
}

struct Ctx<'e, F> {
    z: u8,
    extent: f64,
    buffer: f64,
    emit: &'e mut F,
}

/// Cuts `geom` into the tiles of zoom `z` that it touches and calls `emit` for each piece.
///
/// Lines and polygons are split recursively in halves of the tile range they cover, so each
/// vertex is clipped `O(log tiles)` times rather than once per tile.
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
    let range = |min: Pt, max: Pt| {
        let tile = |v: f64| ((v / extent).floor().max(0.0) as u32).min(max_tile);
        Range {
            x0: tile(min[0] - opts.buffer),
            y0: tile(min[1] - opts.buffer),
            x1: tile(max[0] + opts.buffer),
            y1: tile(max[1] + opts.buffer),
        }
    };
    let mut ctx = Ctx {
        z,
        extent,
        buffer: opts.buffer,
        emit: &mut emit,
    };

    match geom {
        WorldGeom::Point(p) => {
            let p = to_px(p);
            let r = range(p, p);
            for tx in r.x0..=r.x1 {
                for ty in r.y0..=r.y1 {
                    let local = quantize(p, tx, ty, extent);
                    (ctx.emit)(TileCoord::new(z, tx, ty), TileGeom::Points(vec![local]));
                }
            }
        }
        WorldGeom::Line(points) => {
            let px: Vec<Pt> = points.iter().map(to_px).collect();
            if opts.min_size > 0.0 && measure::px_length(&px) < opts.min_size {
                return;
            }
            let px = simplify(&px, opts.tolerance);
            if px.len() < 2 {
                return;
            }
            let (min, max) = bbox(&px);
            split_lines(&[px], range(min, max), &mut ctx);
        }
        WorldGeom::Polygons(polygons) => {
            let mut px_polygons: Vec<Parts> = Vec::with_capacity(polygons.len());
            let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
            for polygon in polygons {
                let rings: Parts = polygon
                    .iter()
                    .map(|ring| {
                        let px: Vec<Pt> = ring.iter().map(to_px).collect();
                        simplify(&px, opts.tolerance)
                    })
                    .collect();
                let Some(exterior) = rings.first().filter(|r| r.len() >= 3) else {
                    continue;
                };
                if opts.min_size > 0.0 && measure::px_area(&rings).sqrt() < opts.min_size {
                    continue;
                }
                let (lo, hi) = bbox(exterior);
                min = [min[0].min(lo[0]), min[1].min(lo[1])];
                max = [max[0].max(hi[0]), max[1].max(hi[1])];
                px_polygons.push(rings);
            }
            if !px_polygons.is_empty() {
                split_polygons(&px_polygons, range(min, max), &mut ctx);
            }
        }
    }
}

fn split_lines<F: FnMut(TileCoord, TileGeom)>(parts: &[Vec<Pt>], r: Range, ctx: &mut Ctx<'_, F>) {
    let Some(halves) = r.split() else {
        let lines: Vec<Vec<[i32; 2]>> = parts
            .iter()
            .map(|part| quantize_path(part, r.x0, r.y0, ctx.extent))
            .filter(|part| part.len() >= 2)
            .collect();
        if !lines.is_empty() {
            (ctx.emit)(TileCoord::new(ctx.z, r.x0, r.y0), TileGeom::Lines(lines));
        }
        return;
    };
    for half in [halves.0, halves.1] {
        let rect = half.rect(ctx.extent, ctx.buffer);
        let clipped: Parts = parts
            .iter()
            .flat_map(|part| clip_line(part, rect))
            .collect();
        if !clipped.is_empty() {
            split_lines(&clipped, half, ctx);
        }
    }
}

fn split_polygons<F: FnMut(TileCoord, TileGeom)>(
    polygons: &[Parts],
    r: Range,
    ctx: &mut Ctx<'_, F>,
) {
    let Some(halves) = r.split() else {
        // Clipping leaves a polygon that the tile border cuts into several parts as one ring
        // joined by zero-width bridges along the border; split those into proper parts.
        let border = ctx.buffer.round() as i32;
        let (lo, hi) = (-border, ctx.extent as i32 + border);
        let mut out = Vec::with_capacity(polygons.len());
        for rings in polygons {
            let Some(q) = quantize_polygon(rings, r.x0, r.y0, ctx.extent) else {
                continue;
            };
            if has_border_overlap(&q, lo, hi) {
                out.extend(merge::resolve_polygon(q));
            } else {
                out.push(q);
            }
        }
        if !out.is_empty() {
            (ctx.emit)(TileCoord::new(ctx.z, r.x0, r.y0), TileGeom::Polygons(out));
        }
        return;
    };
    for half in [halves.0, halves.1] {
        let rect = half.rect(ctx.extent, ctx.buffer);
        let clipped: Vec<Parts> = polygons
            .iter()
            .filter_map(|rings| {
                let exterior = clip_ring(&rings[0], rect);
                if exterior.len() < 3 {
                    return None;
                }
                let mut out = vec![exterior];
                out.extend(
                    rings[1..]
                        .iter()
                        .map(|hole| clip_ring(hole, rect))
                        .filter(|hole| hole.len() >= 3),
                );
                Some(out)
            })
            .collect();
        if !clipped.is_empty() {
            split_polygons(&clipped, half, ctx);
        }
    }
}

/// Quantizes the rings of one polygon and fixes their winding.
fn quantize_polygon(
    rings: &[Vec<Pt>],
    tx: u32,
    ty: u32,
    extent: f64,
) -> Option<Vec<Vec<[i32; 2]>>> {
    let mut out = Vec::with_capacity(rings.len());
    for (i, ring) in rings.iter().enumerate() {
        let mut q = quantize_path(ring, tx, ty, extent);
        if q.len() > 1 && q.first() == q.last() {
            q.pop();
        }
        let area = if q.len() >= 3 { signed_area(&q) } else { 0 };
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

/// Whether two edges of `rings` run along the same stretch of the square border `lo..hi` (both
/// axes), which clipping leaves where it joins separate parts.
fn has_border_overlap(rings: &[Vec<[i32; 2]>], lo: i32, hi: i32) -> bool {
    // Per border side (x = lo, x = hi, y = lo, y = hi): the spans of edges lying on it.
    let mut spans: [Vec<(i32, i32)>; 4] = Default::default();
    for ring in rings {
        for (i, a) in ring.iter().enumerate() {
            let b = ring[(i + 1) % ring.len()];
            for axis in 0..2 {
                if a[axis] != b[axis] {
                    continue;
                }
                let side = match a[axis] {
                    v if v == lo => axis * 2,
                    v if v == hi => axis * 2 + 1,
                    _ => continue,
                };
                let (u, v) = (a[1 - axis], b[1 - axis]);
                if u != v {
                    spans[side].push((u.min(v), u.max(v)));
                }
            }
        }
    }
    spans.iter_mut().any(|side| {
        side.sort_unstable();
        let mut end = i32::MIN;
        side.iter().any(|&(start, stop)| {
            let overlaps = start < end;
            end = end.max(stop);
            overlaps
        })
    })
}

fn signed_area(ring: &[[i32; 2]]) -> i64 {
    let mut sum = 0i64;
    for (i, a) in ring.iter().enumerate() {
        let b = ring[(i + 1) % ring.len()];
        sum += i64::from(a[0]) * i64::from(b[1]) - i64::from(b[0]) * i64::from(a[1]);
    }
    sum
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
        min_size: 0.0,
    };

    fn collect(geom: &WorldGeom, z: u8, opts: &RenderOptions) -> Vec<(TileCoord, TileGeom)> {
        let mut out = Vec::new();
        render(geom, z, opts, |t, g| out.push((t, g)));
        out.sort_by_key(|(t, _)| *t);
        out
    }

    #[test]
    fn point_lands_in_one_tile() {
        assert_eq!(
            collect(&WorldGeom::Point([0.25, 0.75]), 1, &OPTS),
            vec![(
                TileCoord::new(1, 0, 1),
                TileGeom::Points(vec![[2048, 2048]])
            )]
        );
    }

    #[test]
    fn point_on_corner_lands_in_four_buffers() {
        let out = collect(&WorldGeom::Point([0.5, 0.5]), 1, &OPTS);
        assert_eq!(out.len(), 4);
        assert!(out.contains(&(TileCoord::new(1, 1, 1), TileGeom::Points(vec![[0, 0]]))));
        assert!(out.contains(&(
            TileCoord::new(1, 0, 0),
            TileGeom::Points(vec![[4096, 4096]])
        )));
    }

    #[test]
    fn line_is_split_across_tiles() {
        let out = collect(&WorldGeom::Line(vec![[0.1, 0.25], [0.9, 0.25]]), 1, &OPTS);
        let tiles: Vec<_> = out.iter().map(|(t, _)| (t.x, t.y)).collect();
        assert_eq!(tiles, vec![(0, 0), (1, 0)]);
        let TileGeom::Lines(lines) = &out[0].1 else {
            panic!("expected lines")
        };
        assert_eq!(lines[0], vec![[819, 2048], [4160, 2048]]);
    }

    #[test]
    fn polygon_cut_into_parts_by_the_border_is_split() {
        // A "U" at z1 whose bottom bar lies in tile (0, 1) and whose two arms reach up into
        // tile (0, 0): there, the arms are two separate parts.
        let u = vec![
            [0.1, 0.3],
            [0.2, 0.3],
            [0.2, 0.6],
            [0.3, 0.6],
            [0.3, 0.3],
            [0.4, 0.3],
            [0.4, 0.7],
            [0.1, 0.7],
        ];
        let out = collect(&WorldGeom::Polygons(vec![vec![u]]), 1, &OPTS);
        let (_, TileGeom::Polygons(top)) = &out[0] else {
            panic!("expected polygons")
        };
        assert_eq!(out[0].0, TileCoord::new(1, 0, 0));
        assert_eq!(top.len(), 2, "{top:?}");
        for polygon in top {
            assert_eq!(polygon.len(), 1);
            assert!(signed_area(&polygon[0]) > 0, "exterior clockwise");
            assert!(!has_border_overlap(polygon, -64, 4160));
        }
        // The bottom tile holds the whole bar and the arms' feet in one part.
        let (_, TileGeom::Polygons(bottom)) = &out[1] else {
            panic!("expected polygons")
        };
        assert_eq!(bottom.len(), 1);
    }

    #[test]
    fn border_overlap_is_found_only_for_shared_stretches() {
        // Two parts joined along x = -64: the bridge goes down and comes back up.
        let bridged = vec![vec![
            [-64, 0],
            [100, 0],
            [100, 50],
            [-64, 50],
            [-64, 200],
            [100, 200],
            [100, 300],
            [-64, 300],
            [-64, 200],
            [-64, 50],
        ]];
        assert!(has_border_overlap(&bridged, -64, 4160));
        // A polygon that simply runs along the border once.
        let simple = vec![vec![[-64, 0], [100, 0], [100, 300], [-64, 300]]];
        assert!(!has_border_overlap(&simple, -64, 4160));
    }

    #[test]
    fn polygon_is_clipped_and_wound_clockwise() {
        // Counter-clockwise square (in y-down space) crossing the z1 tile border.
        let square = vec![[0.4, 0.1], [0.4, 0.2], [0.6, 0.2], [0.6, 0.1]];
        let out = collect(&WorldGeom::Polygons(vec![vec![square]]), 1, &OPTS);
        assert_eq!(out.len(), 2);
        for (_, g) in &out {
            let TileGeom::Polygons(polygons) = g else {
                panic!("expected polygons")
            };
            assert!(signed_area(&polygons[0][0]) > 0);
        }
    }

    #[test]
    fn large_polygon_fills_every_covered_tile() {
        // Covers x in 0.1..0.9, y in 0.1..0.9 of the world: at z4 that is tiles 1..=14.
        let square = vec![[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]];
        let out = collect(&WorldGeom::Polygons(vec![vec![square]]), 4, &OPTS);
        assert_eq!(out.len(), 14 * 14);
        // An inner tile is fully covered: its polygon is the buffered tile square.
        let (_, inner) = out.iter().find(|(t, _)| t.x == 7 && t.y == 7).unwrap();
        let TileGeom::Polygons(p) = inner else {
            panic!("expected polygons")
        };
        assert_eq!(p[0][0].len(), 4);
        assert!(p[0][0].iter().all(|c| c[0] == -64 || c[0] == 4160));
    }

    #[test]
    fn small_features_are_dropped() {
        let opts = RenderOptions {
            min_size: 16.0,
            ..OPTS
        };
        // 1/100000 of the world at z1 is ~0.08 tile units.
        let tiny = vec![[0.5, 0.5], [0.500_01, 0.5], [0.500_01, 0.500_01]];
        assert_eq!(
            collect(&WorldGeom::Polygons(vec![vec![tiny.clone()]]), 1, &opts).len(),
            0
        );
        assert_eq!(collect(&WorldGeom::Line(tiny), 1, &opts).len(), 0);
    }
}
