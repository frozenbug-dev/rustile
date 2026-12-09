use std::sync::Arc;

use crate::{ColId, LayerId, TileCoord, Value};

/// The geometry a profile asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeomKind {
    Point,
    Line,
    Polygon,
}

/// A feature the profile emitted for a source element, not yet cut into tiles.
#[derive(Debug, Clone)]
pub struct EmittedFeature {
    pub layer: LayerId,
    pub kind: GeomKind,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Order of features inside a layer of a tile (ascending).
    pub sort_key: i32,
    pub attrs: Vec<Attr>,
    /// Lines shorter and polygons smaller (square root of area) than this, in pixels of a
    /// 256 px tile, are dropped below the max zoom. `None` uses the pipeline default.
    pub min_pixel_size: Option<f64>,
}

/// An attribute value, included from `min_zoom` up.
#[derive(Debug, Clone, PartialEq)]
pub struct Attr {
    pub col: ColId,
    pub value: Value,
    pub min_zoom: u8,
}

impl EmittedFeature {
    pub fn zooms(&mut self, min_zoom: u8, max_zoom: u8) -> &mut Self {
        self.min_zoom = min_zoom;
        self.max_zoom = max_zoom;
        self
    }

    pub fn min_zoom(&mut self, min_zoom: u8) -> &mut Self {
        self.min_zoom = min_zoom;
        self
    }

    pub fn min_pixel_size(&mut self, px: f64) -> &mut Self {
        self.min_pixel_size = Some(px);
        self
    }

    pub fn sort_key(&mut self, sort_key: i32) -> &mut Self {
        self.sort_key = sort_key;
        self
    }

    pub fn attr(&mut self, col: ColId, value: impl Into<Value>) -> &mut Self {
        self.attr_from(col, value, 0)
    }

    /// Sets the attribute only when `value` is `Some`.
    pub fn attr_opt(&mut self, col: ColId, value: Option<impl Into<Value>>) -> &mut Self {
        if let Some(value) = value {
            self.attr(col, value);
        }
        self
    }

    /// Sets an attribute that only appears in tiles of zoom `min_zoom` and above.
    pub fn attr_from(&mut self, col: ColId, value: impl Into<Value>, min_zoom: u8) -> &mut Self {
        self.attrs.push(Attr {
            col,
            value: value.into(),
            min_zoom,
        });
        self
    }

    /// Like [`Self::attr_from`], only when `value` is `Some`.
    pub fn attr_opt_from(
        &mut self,
        col: ColId,
        value: Option<impl Into<Value>>,
        min_zoom: u8,
    ) -> &mut Self {
        if let Some(value) = value {
            self.attr_from(col, value, min_zoom);
        }
        self
    }

    /// The attributes present at zoom `z`.
    pub fn attrs_at(&self, z: u8) -> impl Iterator<Item = (ColId, Value)> + '_ {
        self.attrs
            .iter()
            .filter(move |a| a.min_zoom <= z)
            .map(|a| (a.col, a.value.clone()))
    }
}

/// Collects the features a profile emits for one source element.
#[derive(Debug)]
pub struct FeatureCollector {
    features: Vec<EmittedFeature>,
    max_zoom: u8,
}

impl FeatureCollector {
    #[must_use]
    pub fn new(max_zoom: u8) -> Self {
        Self {
            features: Vec::new(),
            max_zoom,
        }
    }

    fn push(&mut self, layer: LayerId, kind: GeomKind) -> &mut EmittedFeature {
        self.features.push(EmittedFeature {
            layer,
            kind,
            min_zoom: 0,
            max_zoom: self.max_zoom,
            sort_key: 0,
            attrs: Vec::new(),
            min_pixel_size: None,
        });
        self.features.last_mut().expect("just pushed")
    }

    pub fn point(&mut self, layer: LayerId) -> &mut EmittedFeature {
        self.push(layer, GeomKind::Point)
    }

    pub fn line(&mut self, layer: LayerId) -> &mut EmittedFeature {
        self.push(layer, GeomKind::Line)
    }

    pub fn polygon(&mut self, layer: LayerId) -> &mut EmittedFeature {
        self.push(layer, GeomKind::Polygon)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }

    pub fn drain(&mut self) -> std::vec::Drain<'_, EmittedFeature> {
        self.features.drain(..)
    }
}

/// Geometry of a feature inside one tile, in tile coordinates (`0..EXTENT`, plus buffer).
#[derive(Debug, Clone, PartialEq)]
pub enum TileGeom {
    Points(Vec<[i32; 2]>),
    Lines(Vec<Vec<[i32; 2]>>),
    /// Polygons, each a list of rings: the exterior first (clockwise in y-down tile space), then
    /// holes. Rings are open: the closing point is not repeated.
    Polygons(Vec<Vec<Vec<[i32; 2]>>>),
}

/// A feature cut to one tile, ready for encoding.
#[derive(Debug, Clone)]
pub struct RenderedFeature {
    pub tile: TileCoord,
    pub layer: LayerId,
    pub geom: TileGeom,
    pub attrs: Arc<[(ColId, Value)]>,
}
