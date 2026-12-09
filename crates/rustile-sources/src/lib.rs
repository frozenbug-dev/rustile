//! Non-OSM sources: osmdata water polygons (shapefiles in EPSG:3857).

use std::path::{Path, PathBuf};

use rustile_core::lon_lat_to_world;
use rustile_geom::{Polygon, clip_ring};
use shapefile::{PolygonRing, ShapeReader};

pub use shapefile::Error;

/// Half the width of the EPSG:3857 world, in meters.
const HALF_WORLD: f64 = 20_037_508.342_789_244;

/// Finds the `.shp` file in `path` (a file, or a directory holding exactly one).
pub fn find_shapefile(path: &Path) -> std::io::Result<PathBuf> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    std::fs::read_dir(path)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "shp"))
        .ok_or_else(|| std::io::Error::other(format!("no .shp file in {}", path.display())))
}

/// Reads the polygons of an EPSG:3857 shapefile that intersect `bounds`
/// (`[min_lon, min_lat, max_lon, max_lat]`), clipped to it, in world coordinates.
pub fn read_polygons(path: &Path, bounds: [f64; 4]) -> Result<Vec<Polygon>, Error> {
    let [min_lon, min_lat, max_lon, max_lat] = bounds;
    let (lo, hi) = (
        lon_lat_to_world(min_lon, max_lat),
        lon_lat_to_world(max_lon, min_lat),
    );
    let rect = [lo[0], lo[1], hi[0], hi[1]];
    let to_world = |p: &shapefile::Point| {
        [
            f64::midpoint(p.x / HALF_WORLD, 1.0),
            (1.0 - p.y / HALF_WORLD) / 2.0,
        ]
    };

    let mut reader = ShapeReader::from_path(find_shapefile(path)?)?;
    let mut out = Vec::new();
    for shape in reader.iter_shapes_as::<shapefile::Polygon>() {
        let shape = shape?;
        let bbox = shape.bbox();
        let (bmin, bmax) = (to_world(&bbox.min), to_world(&bbox.max));
        // In world space y points south, so the shape's max y is its min world y.
        if bmax[0] < rect[0] || bmin[0] > rect[2] || bmax[1] > rect[3] || bmin[1] < rect[1] {
            continue;
        }
        let mut polygons: Vec<Polygon> = Vec::new();
        // Holes attach to the last outer ring, but only if that ring survived clipping.
        let mut outer_kept = false;
        for ring in shape.rings() {
            let (points, outer) = match ring {
                PolygonRing::Outer(p) => (p, true),
                PolygonRing::Inner(p) => (p, false),
            };
            let world: Vec<_> = points.iter().map(to_world).collect();
            let clipped = clip_ring(&world, rect);
            let kept = clipped.len() >= 3;
            if outer {
                outer_kept = kept;
                if kept {
                    polygons.push(vec![clipped]);
                }
            } else if kept
                && outer_kept
                && let Some(polygon) = polygons.last_mut()
            {
                polygon.push(clipped);
            }
        }
        out.extend(polygons);
    }
    Ok(out)
}
