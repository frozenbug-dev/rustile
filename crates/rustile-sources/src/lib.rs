//! Non-OSM sources: shapefiles, such as osmdata water polygons (EPSG:3857), Natural Earth and
//! timezone-boundary-builder's time zones (both EPSG:4326).

use std::path::{Path, PathBuf};

use rustile_core::{WorldPoint, lon_lat_to_world};
use rustile_geom::{Polygon, clip_ring};
use shapefile::dbase::FieldValue;
use shapefile::{PolygonRing, Shape, ShapeReader};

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
    let rect = world_rect(bounds);
    let mut reader = ShapeReader::from_path(find_shapefile(path)?)?;
    let mut out = Vec::new();
    for shape in reader.iter_shapes_as::<shapefile::Polygon>() {
        out.extend(clip_polygon(&shape?, Projection::WebMercator, rect));
    }
    Ok(out)
}

/// Reads the polygon shapes of a shapefile that intersect `bounds`
/// (`[min_lon, min_lat, max_lon, max_lat]`), clipped to it, with their attributes (as
/// [`read_shapes`] gives them). Each shape stays one feature, its parts in
/// [`ShapeGeom::Polygons`]; shapes entirely outside `bounds` are left out.
pub fn read_clipped_polygons(
    path: &Path,
    projection: Projection,
    bounds: [f64; 4],
) -> Result<Vec<ShapeFeature>, Error> {
    let rect = world_rect(bounds);
    let mut reader = shapefile::Reader::from_path(find_shapefile(path)?)?;
    let mut out = Vec::new();
    for item in reader.iter_shapes_and_records_as::<shapefile::Polygon, shapefile::dbase::Record>()
    {
        let (shape, record) = item?;
        let polygons = clip_polygon(&shape, projection, rect);
        if polygons.is_empty() {
            continue;
        }
        out.push(ShapeFeature {
            geom: ShapeGeom::Polygons(polygons),
            attrs: record_attrs(record),
        });
    }
    Ok(out)
}

/// `bounds` (`[min_lon, min_lat, max_lon, max_lat]`) as `[min_x, min_y, max_x, max_y]` in world
/// coordinates.
fn world_rect(bounds: [f64; 4]) -> [f64; 4] {
    let [min_lon, min_lat, max_lon, max_lat] = bounds;
    let (lo, hi) = (
        lon_lat_to_world(min_lon, max_lat),
        lon_lat_to_world(max_lon, min_lat),
    );
    [lo[0], lo[1], hi[0], hi[1]]
}

/// The polygons of `shape` clipped to `rect` (world coordinates); none when its bounding box
/// misses `rect`.
fn clip_polygon(
    shape: &shapefile::Polygon,
    projection: Projection,
    rect: [f64; 4],
) -> Vec<Polygon> {
    let to_world = |p: &shapefile::Point| projection.to_world(p.x, p.y);
    let bbox = shape.bbox();
    let (bmin, bmax) = (to_world(&bbox.min), to_world(&bbox.max));
    // In world space y points south, so the shape's max y is its min world y.
    if bmax[0] < rect[0] || bmin[0] > rect[2] || bmax[1] > rect[3] || bmin[1] < rect[1] {
        return Vec::new();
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
    polygons
}

/// The attributes of a record, as text, keyed by lowercase field name and sorted.
fn record_attrs(record: shapefile::dbase::Record) -> Vec<(String, String)> {
    let mut attrs: Vec<(String, String)> = record
        .into_iter()
        .filter_map(|(k, v)| field_text(v).map(|v| (k.to_lowercase(), v)))
        .collect();
    attrs.sort();
    attrs
}

/// The coordinate system of a shapefile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    /// EPSG:3857, in meters.
    WebMercator,
    /// EPSG:4326, longitude and latitude in degrees.
    LonLat,
}

impl Projection {
    fn to_world(self, x: f64, y: f64) -> WorldPoint {
        match self {
            Self::WebMercator => [
                f64::midpoint(x / HALF_WORLD, 1.0),
                (1.0 - y / HALF_WORLD) / 2.0,
            ],
            Self::LonLat => lon_lat_to_world(x, y),
        }
    }
}

/// The geometry of one [`ShapeFeature`], in world coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeGeom {
    Point(WorldPoint),
    Line(Vec<WorldPoint>),
    /// All polygons of one shape, so measurements (area) cover the whole shape.
    Polygons(Vec<Polygon>),
}

/// A shape with its attributes, as text (numbers are formatted, integers without a fraction),
/// keyed by lowercase field name.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeFeature {
    pub geom: ShapeGeom,
    pub attrs: Vec<(String, String)>,
}

impl ShapeFeature {
    /// The value of attribute `key`.
    #[must_use]
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Reads every shape of a shapefile with its attributes. Multi-part lines and points become one
/// feature per part; polygons stay one feature per shape.
pub fn read_shapes(path: &Path, projection: Projection) -> Result<Vec<ShapeFeature>, Error> {
    let mut reader = shapefile::Reader::from_path(find_shapefile(path)?)?;
    let mut out = Vec::new();
    for item in reader.iter_shapes_and_records() {
        let (shape, record) = item?;
        let mut attrs = record_attrs(record);
        let world = |p: &shapefile::Point| projection.to_world(p.x, p.y);
        let geoms: Vec<ShapeGeom> = match shape {
            Shape::Point(p) => vec![ShapeGeom::Point(world(&p))],
            Shape::Multipoint(m) => m
                .points()
                .iter()
                .map(|p| ShapeGeom::Point(world(p)))
                .collect(),
            Shape::Polyline(l) => l
                .parts()
                .iter()
                .map(|part| ShapeGeom::Line(part.iter().map(world).collect()))
                .collect(),
            Shape::Polygon(polygon) => {
                let mut polygons: Vec<Polygon> = Vec::new();
                for ring in polygon.rings() {
                    match ring {
                        PolygonRing::Outer(p) => polygons.push(vec![p.iter().map(world).collect()]),
                        PolygonRing::Inner(p) => {
                            if let Some(last) = polygons.last_mut() {
                                last.push(p.iter().map(world).collect());
                            }
                        }
                    }
                }
                vec![ShapeGeom::Polygons(polygons)]
            }
            _ => Vec::new(),
        };
        let last = geoms.len().saturating_sub(1);
        for (i, geom) in geoms.into_iter().enumerate() {
            let attrs = if i == last {
                std::mem::take(&mut attrs)
            } else {
                attrs.clone()
            };
            out.push(ShapeFeature { geom, attrs });
        }
    }
    Ok(out)
}

fn field_text(value: FieldValue) -> Option<String> {
    let number = |v: f64| {
        if v.fract() == 0.0 && v.abs() < 1e15 {
            format!("{}", v as i64)
        } else {
            v.to_string()
        }
    };
    match value {
        FieldValue::Character(v) => {
            let v = v?
                .trim_matches(|c: char| c == '\0' || c.is_whitespace())
                .to_owned();
            (!v.is_empty()).then_some(v)
        }
        FieldValue::Numeric(v) => v.map(number),
        FieldValue::Float(v) => v.map(|v| number(f64::from(v))),
        FieldValue::Double(v) | FieldValue::Currency(v) => Some(number(v)),
        FieldValue::Integer(v) => Some(v.to_string()),
        FieldValue::Logical(v) => v.map(|v| v.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projections_agree() {
        let (lon, lat) = (26.1f64, 44.43f64);
        let a = Projection::LonLat.to_world(lon, lat);
        // The same point in EPSG:3857 meters.
        let x = lon / 180.0 * HALF_WORLD;
        let y = (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0)
            .tan()
            .ln()
            / std::f64::consts::PI
            * HALF_WORLD;
        let b = Projection::WebMercator.to_world(x, y);
        assert!((a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6);
    }

    #[test]
    fn formats_fields() {
        assert_eq!(
            field_text(FieldValue::Numeric(Some(3.0))).as_deref(),
            Some("3")
        );
        assert_eq!(
            field_text(FieldValue::Numeric(Some(1.5))).as_deref(),
            Some("1.5")
        );
        assert_eq!(field_text(FieldValue::Character(Some("  ".into()))), None);
    }
}
