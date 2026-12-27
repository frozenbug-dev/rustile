//! Which building an interior belongs to (`--indoor`).
//!
//! OSM does not link rooms to their building, and the profile sees one element at a time, so the
//! match is made here, by location. While the OSM passes run, the rendered pieces of the indoor
//! layers are held back in a file, and only a point and the floors of each element stay in
//! memory. Once every element is known, one more pass over the buildings finds those around the
//! points (`osm_source.rs`). [`Interiors::release`] then adds the `building` attribute and hands
//! the pieces to the feature store, along with the outlines of the buildings that were found.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use rustile_core::{
    ColId, FeatureCollector, GeomKind, LayerId, Profile, RenderedFeature, SourceFeature, Value,
    WorldPoint, decode_feature, encode_feature,
};
use rustile_geom::{Polygon, Ring, WORLD_METERS, WorldGeom, line_length, point_in_ring};
use rustile_shortbread::INTERIOR_LAYERS;
use rustile_sort::FeatureStore;
use tracing::info;

use crate::pipeline::{Geometry, Renderer};

/// Points this close to an outline are inside (world units, 0.1 Web Mercator metres). Entrances
/// are nodes of the outline itself, and outer walls run along it, where rounding decides on
/// which side a point falls.
const EDGE: f64 = 0.1 / WORLD_METERS;

/// Zoom of the cells that tell whether anything indoor is near a building (about 1.7 km wide in
/// Romania), from one node of its outline. Wider buildings may be missed.
const NEAR_ZOOM: u8 = 14;

/// Zoom of the cells that hold the points themselves, about as large as a building.
const POINT_ZOOM: u8 = 18;

/// One indoor element, wherever its pieces are.
#[derive(Debug)]
struct Element {
    /// [`SourceFeature::source_key`].
    source: u64,
    /// A point inside the element.
    inner: WorldPoint,
    levels: Box<[f64]>,
}

/// The encoded pieces of one element, until [`Interiors::add`].
#[derive(Debug, Default)]
pub(crate) struct Pieces {
    data: Vec<u8>,
    levels: Vec<f64>,
}

impl Pieces {
    /// Adds a piece as it would go to the feature store.
    pub(crate) fn add(&mut self, key: u64, source: u64, feature: &RenderedFeature) {
        self.data.extend(key.to_le_bytes());
        self.data.extend(source.to_le_bytes());
        let len_at = self.data.len();
        self.data.extend([0; 4]);
        encode_feature(feature, &mut self.data);
        let len = u32::try_from(self.data.len() - len_at - 4).expect("a piece is below 4 GiB");
        self.data[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    }

    /// Whether everything was too small to draw.
    pub(crate) fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub(crate) fn add_level(&mut self, attrs: &[(ColId, Value)], column: ColId) {
        if let Some((_, Value::F64(level))) = attrs.iter().find(|(col, _)| *col == column) {
            self.levels.push(*level);
        }
    }
}

/// The indoor features of a build, held back until their buildings are known.
#[derive(Debug)]
pub(crate) struct Interiors {
    path: PathBuf,
    held: Mutex<Held>,
}

#[derive(Debug)]
struct Held {
    file: BufWriter<File>,
    /// The first failed write, returned by [`Interiors::index`].
    error: Option<std::io::Error>,
    elements: Vec<Element>,
}

impl Interiors {
    /// Creates the file of the held pieces in `dir`.
    pub(crate) fn create(dir: &Path) -> Result<Self> {
        let path = dir.join("pieces.bin");
        let create = || {
            std::fs::create_dir_all(dir)?;
            File::create(&path)
        };
        let file = create().with_context(|| format!("creating {}", path.display()))?;
        Ok(Self {
            path,
            held: Mutex::new(Held {
                file: BufWriter::with_capacity(1 << 20, file),
                error: None,
                elements: Vec::new(),
            }),
        })
    }

    /// The `level` column of `layer` when its features are held back.
    pub(crate) fn holds(layer: LayerId) -> Option<ColId> {
        INTERIOR_LAYERS
            .iter()
            .find(|l| l.layer == layer)
            .map(|l| l.level)
    }

    /// Holds back the pieces of the element `source` ([`SourceFeature::source_key`]).
    pub(crate) fn add(&self, source: u64, geometry: &dyn Geometry, pieces: Pieces) {
        let Some(inner) = inner_point(geometry) else {
            return;
        };
        let mut levels = pieces.levels;
        sort_levels(&mut levels);
        let mut held = self.held.lock().expect("no panics while writing");
        if let Err(e) = held.file.write_all(&pieces.data) {
            held.error.get_or_insert(e);
        }
        held.elements.push(Element {
            source,
            inner,
            levels: levels.into(),
        });
    }

    /// Ends the holding back, and indexes the elements by location.
    pub(crate) fn index(self) -> Result<Index> {
        let mut held = self.held.into_inner().expect("no panics while writing");
        let result = held.error.map_or_else(|| held.file.flush(), Err);
        result.with_context(|| format!("writing {}", self.path.display()))?;
        Ok(Index::new(self.path, held.elements))
    }
}

fn sort_levels(levels: &mut Vec<f64>) {
    levels.sort_unstable_by(f64::total_cmp);
    levels.dedup();
}

/// A point inside of an area, halfway along a line, or the node itself.
fn inner_point(geometry: &dyn Geometry) -> Option<WorldPoint> {
    if let Some(WorldGeom::Point(p)) = geometry.build(GeomKind::Point) {
        return Some(p);
    }
    let Some(WorldGeom::Line(line)) = geometry.build(GeomKind::Line) else {
        return None;
    };
    let mut left = line_length(&line) / 2.0;
    for w in line.windows(2) {
        let length = line_length(w);
        if length >= left && length > 0.0 {
            let t = left / length;
            return Some([0, 1].map(|i| w[0][i] + (w[1][i] - w[0][i]) * t));
        }
        left -= length;
    }
    line.last().copied()
}

/// The indoor elements by location, to find those inside of a building.
#[derive(Debug)]
pub(crate) struct Index {
    pieces: PathBuf,
    elements: Vec<Element>,
    /// Cells of [`NEAR_ZOOM`] with an element, and the cells around them.
    near: HashSet<[u32; 2]>,
    /// Elements by cell of [`POINT_ZOOM`].
    points: HashMap<[u32; 2], Vec<u32>>,
}

fn cell(p: WorldPoint, zoom: u8) -> [u32; 2] {
    let n = f64::from(1u32 << zoom);
    p.map(|v| (v * n).clamp(0.0, n - 1.0) as u32)
}

impl Index {
    fn new(pieces: PathBuf, elements: Vec<Element>) -> Self {
        let mut near = HashSet::new();
        let mut points: HashMap<_, Vec<u32>> = HashMap::new();
        for (i, element) in elements.iter().enumerate() {
            let [x, y] = cell(element.inner, NEAR_ZOOM);
            for x in x.saturating_sub(1)..=x + 1 {
                near.extend((y.saturating_sub(1)..=y + 1).map(|y| [x, y]));
            }
            let i = u32::try_from(i).expect("below 4 billion elements");
            points
                .entry(cell(element.inner, POINT_ZOOM))
                .or_default()
                .push(i);
        }
        Self {
            pieces,
            elements,
            near,
            points,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Whether a building with `p` on its outline may have anything indoor inside of it.
    pub(crate) fn is_near(&self, p: WorldPoint) -> bool {
        self.near.contains(&cell(p, NEAR_ZOOM))
    }

    /// The building `f` when any element is inside of it.
    pub(crate) fn building(&self, f: &SourceFeature<'_>, polygons: &[Polygon]) -> Option<Building> {
        let mut inside = Vec::new();
        for rings in polygons {
            let Some(exterior) = rings.first() else {
                continue;
            };
            let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
            for p in exterior {
                for i in 0..2 {
                    min[i] = min[i].min(p[i] - EDGE);
                    max[i] = max[i].max(p[i] + EDGE);
                }
            }
            let ([x0, y0], [x1, y1]) = (cell(min, POINT_ZOOM), cell(max, POINT_ZOOM));
            for i in (y0..=y1)
                .flat_map(|y| (x0..=x1).map(move |x| [x, y]))
                .filter_map(|cell| self.points.get(&cell))
                .flatten()
            {
                if contains(rings, self.elements[*i as usize].inner) {
                    inside.push(*i);
                }
            }
        }
        (!inside.is_empty()).then(|| Building {
            source: f.source_key(),
            id: rustile_shortbread::building_id(f),
            area: f.area(),
            names: ["name", "name:en", "name:de"].map(|key| f.tag(key).map(Into::into)),
            polygons: polygons.to_vec(),
            inside,
        })
    }

    /// The building of each element. An element inside of several belongs to the largest: a tower
    /// on top of a mall is often mapped inside of it, and the mall has one set of floors.
    fn choose<'b>(
        &self,
        buildings: impl IntoIterator<Item = &'b Building>,
    ) -> Vec<Option<&'b Building>> {
        let mut chosen: Vec<Option<&Building>> = vec![None; self.elements.len()];
        for building in buildings {
            for &i in &building.inside {
                let best = &mut chosen[i as usize];
                // The lower id at equal areas: `buildings` are in no fixed order.
                if best.is_none_or(|b| {
                    (building.area.total_cmp(&b.area))
                        .then(b.id.total_cmp(&building.id))
                        .is_gt()
                }) {
                    *best = Some(building);
                }
            }
        }
        chosen
    }

    /// Adds the held pieces to `store` with their building, and the outline of each building.
    pub(crate) fn release<P: Profile>(
        self,
        buildings: &[Building],
        renderer: &Renderer<'_, P>,
        store: &FeatureStore,
    ) -> Result<()> {
        let chosen = self.choose(buildings);
        let mut by_element = HashMap::new();
        let mut floors: HashMap<u64, (&Building, Vec<f64>)> = HashMap::new();
        for (element, building) in self.elements.iter().zip(&chosen) {
            let Some(building) = building else {
                continue;
            };
            by_element.insert(element.source, building.id);
            let (_, levels) = floors
                .entry(building.source)
                .or_insert_with(|| (building, Vec::new()));
            levels.extend(&element.levels);
        }

        let mut out = store.writer();
        let read = |e| format!("reading {}: {e}", self.pieces.display());
        let mut file = BufReader::with_capacity(1 << 20, File::open(&self.pieces)?);
        let mut data = Vec::new();
        loop {
            let mut head = [0; 20];
            match file.read_exact(&mut head) {
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                result => result.map_err(read).map_err(anyhow::Error::msg)?,
            }
            let u64_at = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().expect("8 bytes"));
            let (key, source) = (u64_at(0), u64_at(8));
            let len = u32::from_le_bytes(head[16..].try_into().expect("4 bytes"));
            data.resize(len as usize, 0);
            file.read_exact(&mut data)
                .map_err(read)
                .map_err(anyhow::Error::msg)?;
            let mut feature = decode_feature(&data)?;
            // The low byte of a source is the feature's position among those of its element.
            if let Some(&id) = by_element.get(&(source >> 8)) {
                let layer = INTERIOR_LAYERS.iter().find(|l| l.layer == feature.layer);
                let column = layer.expect("only these are held back").building;
                let building = (column, Value::F64(id));
                feature.attrs = feature.attrs.iter().cloned().chain([building]).collect();
            }
            out.add(key, source, &feature);
        }

        for (building, levels) in floors.values_mut() {
            sort_levels(levels);
            let names = building.names.each_ref().map(Option::as_deref);
            let mut collector = FeatureCollector::new(rustile_shortbread::INDOOR_ZOOM);
            rustile_shortbread::indoor_building(
                building.id,
                names,
                levels,
                building.area,
                &mut collector,
            );
            renderer.render(&mut collector, building.source, *building, &mut out);
        }
        info!(
            elements = self.elements.len(),
            inside = by_element.len(),
            buildings = floors.len(),
            "matched interiors to buildings"
        );
        drop(std::fs::remove_file(&self.pieces));
        Ok(())
    }
}

/// A building with something indoor inside of it.
#[derive(Debug)]
pub(crate) struct Building {
    source: u64,
    /// See [`rustile_shortbread::building_id`].
    id: f64,
    /// Square Web Mercator metres.
    area: f64,
    /// `name`, `name:en` and `name:de`.
    names: [Option<Box<str>>; 3],
    polygons: Vec<Polygon>,
    /// Positions in [`Index::elements`].
    inside: Vec<u32>,
}

impl Geometry for Building {
    fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
        (kind == GeomKind::Polygon).then(|| WorldGeom::Polygons(self.polygons.clone()))
    }
}

/// Whether `p` is inside of a polygon or on its edge, which holes have too.
fn contains(rings: &[Ring], p: WorldPoint) -> bool {
    rings.iter().any(|ring| is_on_edge(ring, p))
        || rings.split_first().is_some_and(|(exterior, holes)| {
            point_in_ring(p, exterior) && !holes.iter().any(|hole| point_in_ring(p, hole))
        })
}

fn is_on_edge(ring: &[WorldPoint], p: WorldPoint) -> bool {
    ring.windows(2).any(|w| {
        let (a, b) = (w[0], w[1]);
        let d = [b[0] - a[0], b[1] - a[1]];
        let length2 = d[0] * d[0] + d[1] * d[1];
        let t = if length2 > 0.0 {
            (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / length2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (p[0] - a[0] - d[0] * t).hypot(p[1] - a[1] - d[1] * t) <= EDGE
    })
}

#[cfg(test)]
mod tests {
    use rustile_core::ElementKind;

    use super::*;

    const M: f64 = 1.0 / WORLD_METERS;

    /// A closed square ring, in metres from the middle of the world.
    fn square(from: f64, to: f64) -> Ring {
        [[from, from], [to, from], [to, to], [from, to], [from, from]]
            .map(|p| p.map(|v| 0.5 + v * M))
            .to_vec()
    }

    fn index(points: &[WorldPoint]) -> Index {
        let elements = points.iter().enumerate().map(|(i, p)| Element {
            source: i as u64,
            inner: p.map(|v| 0.5 + v * M),
            levels: Box::new([0.0]),
        });
        Index::new(PathBuf::new(), elements.collect())
    }

    #[test]
    fn finds_what_is_inside_and_on_the_outline() {
        // In the middle, on the outline, outside, in the courtyard, and on the courtyard's wall.
        let index = index(&[
            [10.0, 10.0],
            [0.0, 30.0],
            [-5.0, 30.0],
            [50.0, 50.0],
            [40.0, 50.0],
        ]);
        let tags = [("building", "yes"), ("name", "Mall")];
        let f = SourceFeature::new(ElementKind::Way, 7, &tags, true);
        let polygon = vec![square(0.0, 100.0), square(40.0, 60.0)];
        let mut found = index.building(&f, &[polygon]).unwrap();
        found.inside.sort_unstable();
        assert_eq!(found.inside, [0, 1, 4]);
        assert_eq!(found.names[0].as_deref(), Some("Mall"));
        assert!(index.building(&f, &[vec![square(200.0, 210.0)]]).is_none());
        assert!(index.is_near([0.5 + 1000.0 * M; 2]));
        assert!(!index.is_near([0.6; 2]));
    }

    #[test]
    fn the_largest_building_wins_in_any_order() {
        let index = index(&[[10.0, 10.0], [50.0, 50.0]]);
        let tags = [("building", "yes")];
        let building = |id, area, size| {
            let f = SourceFeature::new(ElementKind::Way, id, &tags, true);
            let found = index.building(&f, &[vec![square(0.0, size)]]).unwrap();
            Building { area, ..found }
        };
        let (mall, twin) = (building(5, 9.0, 100.0), building(6, 9.0, 100.0));
        let tower = building(1, 4.0, 20.0);
        assert_eq!(tower.inside, [0]);
        for order in [[&tower, &twin, &mall], [&mall, &twin, &tower]] {
            let ids = index.choose(order).into_iter().map(|b| b.unwrap().id);
            assert_eq!(ids.collect::<Vec<_>>(), [10.0, 10.0]);
        }
    }

    #[test]
    fn a_line_is_where_its_middle_is() {
        struct Line;
        impl Geometry for Line {
            fn build(&self, kind: GeomKind) -> Option<WorldGeom> {
                let line = vec![[0.0, 0.0], [0.1, 0.0], [0.1, 0.0], [0.4, 0.0]];
                (kind == GeomKind::Line).then_some(WorldGeom::Line(line))
            }
        }
        let p = inner_point(&Line).unwrap();
        assert!((p[0] - 0.2).abs() < 1e-12 && p[1] == 0.0);
    }
}
