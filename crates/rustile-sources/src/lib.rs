//! Non-OSM sources: shapefiles, such as osmdata water polygons (EPSG:3857), Natural Earth and
//! timezone-boundary-builder's time zones (both EPSG:4326). Also the Wikipedia importance file.

mod importance;

use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rustile_core::{WorldPoint, lon_lat_to_world};
use rustile_geom::{Polygon, clip_ring};
use shapefile::dbase::{self, FieldValue};
use shapefile::{PolygonRing, ReadableShape, Shape};

pub use importance::read_importance;
pub use shapefile::Error;

/// Half the width of the EPSG:3857 world, in meters.
const HALF_WORLD: f64 = 20_037_508.342_789_244;

/// Finds the `.shp` file in `path` (a file, or a directory holding exactly one).
pub fn find_shapefile(path: &Path) -> io::Result<PathBuf> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    std::fs::read_dir(path)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "shp"))
        .ok_or_else(|| io::Error::other(format!("no .shp file in {}", path.display())))
}

/// Reads the polygons of an EPSG:3857 shapefile that intersect `bounds`
/// (`[min_lon, min_lat, max_lon, max_lat]`), clipped to it, in world coordinates.
pub fn read_polygons(path: &Path, bounds: [f64; 4]) -> Result<Vec<Polygon>, Error> {
    let shapes = read_intersecting(
        &find_shapefile(path)?,
        Projection::WebMercator,
        world_rect(bounds),
    )?;
    Ok(shapes.into_iter().flat_map(|(_, p)| p).collect())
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
    let shp = find_shapefile(path)?;
    let shapes = read_intersecting(&shp, projection, world_rect(bounds))?;
    let mut dbf = dbase::Reader::from_path(shp.with_extension("dbf"))?;
    // The nth attribute record belongs to the nth shape; both are in ascending order.
    let mut records = dbf.iter_records().enumerate();
    let mut out = Vec::with_capacity(shapes.len());
    for (index, polygons) in shapes {
        let Some((_, record)) = records.find(|(n, _)| *n == index) else {
            break;
        };
        out.push(ShapeFeature {
            geom: ShapeGeom::Polygons(polygons),
            attrs: record_attrs(record?),
        });
    }
    Ok(out)
}

/// Bytes of a record up to and including its bounding box: number and length (big-endian
/// `i32`s), then shape type (`i32`), min x, min y, max x and max y (`f64`s), little-endian.
const RECORD_PREFIX: usize = 44;

/// The polygon shapes of the `.shp` file `shp` that are not empty after clipping to `rect`
/// (world coordinates), each with its index in the file, in file order.
///
/// Records are read in parallel, and those whose bounding box misses `rect` are skipped without
/// reading their points: the water polygons are 1.3 GB, of which an extract needs a few shapes.
fn read_intersecting(
    shp: &Path,
    projection: Projection,
    rect: [f64; 4],
) -> Result<Vec<(usize, Vec<Polygon>)>, Error> {
    record_offsets(shp)?
        .into_par_iter()
        .enumerate()
        .map_init(
            // Each job has its own file, as reading moves the file's position.
            || (File::open(shp), Vec::new()),
            |(file, buf), (index, offset)| {
                let file = file
                    .as_mut()
                    .map_err(|e| io::Error::new(e.kind(), e.to_string()))?;
                let Some(shape) = read_record(file, buf, offset, projection, rect)? else {
                    return Ok(None);
                };
                let polygons = clip_polygon(&shape, projection, rect);
                Ok((!polygons.is_empty()).then_some((index, polygons)))
            },
        )
        .filter_map(Result::transpose)
        .collect()
}

/// Reads the polygon record at byte `offset`; `None` when its bounding box misses `rect`. `buf`
/// is scratch space.
fn read_record(
    file: &mut File,
    buf: &mut Vec<u8>,
    offset: u64,
    projection: Projection,
    rect: [f64; 4],
) -> Result<Option<shapefile::Polygon>, Error> {
    file.seek(SeekFrom::Start(offset))?;
    buf.clear();
    // Records without a bounding box (null shapes, points) can be shorter than the prefix.
    file.by_ref().take(RECORD_PREFIX as u64).read_to_end(buf)?;
    let words = buf
        .get(4..8)
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    let size = record_bytes(words)?;
    let end = 8 + size as usize;
    if end >= RECORD_PREFIX && buf.len() == RECORD_PREFIX {
        let coord = |i: usize| {
            let at = 12 + 8 * i;
            f64::from_le_bytes(buf[at..at + 8].try_into().expect("8 bytes"))
        };
        let min = projection.to_world(coord(0), coord(1));
        let max = projection.to_world(coord(2), coord(3));
        // In world space y points south, so the shape's max y is its min world y.
        if max[0] < rect[0] || min[0] > rect[2] || max[1] > rect[3] || min[1] < rect[1] {
            return Ok(None);
        }
    }
    file.take(end.saturating_sub(buf.len()) as u64)
        .read_to_end(buf)?;
    let content = &buf[8..end.min(buf.len())];
    shapefile::Polygon::read_from(&mut Cursor::new(content), size).map(Some)
}

/// The size in bytes a big-endian count of 16-bit words stands for.
fn record_bytes(words: &[u8]) -> Result<i32, Error> {
    i32::from_be_bytes(words.try_into().expect("4 bytes"))
        .checked_mul(2)
        .filter(|n| *n >= 0)
        .ok_or(Error::InvalidShapeRecordSize)
}

/// The byte offset of every record of the `.shp` file `shp`: from its `.shx` index, or by
/// walking the records when there is none.
fn record_offsets(shp: &Path) -> Result<Vec<u64>, Error> {
    const HEADER: usize = 100;
    let shx = shp.with_extension("shx");
    if shx.exists() {
        let index = std::fs::read(shx)?;
        return index
            .get(HEADER..)
            .unwrap_or_default()
            .as_chunks::<8>()
            .0
            .iter()
            .map(|entry| Ok(u64::from(record_bytes(&entry[..4])?.unsigned_abs())))
            .collect();
    }
    let mut file = File::open(shp)?;
    let len = file.metadata()?.len();
    let mut offsets = Vec::new();
    let mut offset = HEADER as u64;
    while offset < len {
        offsets.push(offset);
        file.seek(SeekFrom::Start(offset))?;
        let mut header = [0u8; 8];
        file.read_exact(&mut header)?;
        offset += 8 + u64::from(record_bytes(&header[4..])?.unsigned_abs());
    }
    Ok(offsets)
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

/// The polygons of `shape` clipped to `rect` (world coordinates).
fn clip_polygon(
    shape: &shapefile::Polygon,
    projection: Projection,
    rect: [f64; 4],
) -> Vec<Polygon> {
    let to_world = |p: &shapefile::Point| projection.to_world(p.x, p.y);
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
fn record_attrs(record: dbase::Record) -> Vec<(String, String)> {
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

    /// A square with a hole, `size` meters wide, with its lower left corner at `x`, `y`.
    fn square(x: f64, y: f64, size: f64) -> shapefile::Polygon {
        let ring = |inset: f64| {
            let (x0, y0) = (x + inset, y + inset);
            let (x1, y1) = (x + size - inset, y + size - inset);
            [(x0, y0), (x0, y1), (x1, y1), (x1, y0), (x0, y0)]
                .map(|(x, y)| shapefile::Point::new(x, y))
                .to_vec()
        };
        shapefile::Polygon::with_rings(vec![
            PolygonRing::Outer(ring(0.0)),
            PolygonRing::Inner(ring(size / 4.0)),
        ])
    }

    #[test]
    fn reads_only_intersecting_shapes_in_file_order() {
        let dir = std::env::temp_dir().join(format!("rustile-shapes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shp = dir.join("squares.shp");
        // 200 squares of 1 km along the equator, one every 10 km from the null island.
        let table =
            dbase::TableWriterBuilder::new().add_character_field("NAME".try_into().unwrap(), 10);
        let mut writer = shapefile::Writer::from_path(&shp, table).unwrap();
        for i in 0..200 {
            let mut record = dbase::Record::default();
            record.insert(
                "NAME".to_owned(),
                FieldValue::Character(Some(format!("s{i}"))),
            );
            let shape = square(f64::from(i) * 10_000.0, 0.0, 1000.0);
            writer.write_shape_and_record(&shape, &record).unwrap();
        }
        drop(writer);

        // 0.2 to 0.8 degrees east is about 22 to 89 km: squares 3 to 8.
        let bounds = [0.2, -1.0, 0.8, 1.0];
        let read = || {
            let polygons = read_polygons(&dir, bounds).unwrap();
            let shapes = read_clipped_polygons(&shp, Projection::WebMercator, bounds).unwrap();
            (polygons, shapes)
        };
        let (polygons, shapes) = read();
        let names: Vec<_> = shapes.iter().filter_map(|s| s.attr("name")).collect();
        assert_eq!(names, ["s3", "s4", "s5", "s6", "s7", "s8"]);
        assert_eq!(polygons.len(), 6);
        assert!(polygons.iter().all(|p| p.len() == 2), "holes are kept");
        for (polygon, shape) in polygons.iter().zip(&shapes) {
            assert_eq!(shape.geom, ShapeGeom::Polygons(vec![polygon.clone()]));
        }

        // Without the index, records are found by walking the file.
        std::fs::remove_file(shp.with_extension("shx")).unwrap();
        assert_eq!(read(), (polygons, shapes));

        // A truncated file is an error, not fewer shapes.
        let len = std::fs::metadata(&shp).unwrap().len();
        let file = File::options().write(true).open(&shp).unwrap();
        file.set_len(len - 100).unwrap();
        assert!(read_polygons(&dir, [-180.0, -85.0, 180.0, 85.0]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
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
