//! `mlt-core` integration: turns the features of one tile into MLT (or MVT) bytes.

use mlt_core::encoder::{EncoderConfig, Network, Profile};
use mlt_core::fast_mvt::MvtTileBuilder;
use mlt_core::geo_types::Coord;
use mlt_core::{GeometryType, LayerWriter, PropKind};
use rustile_core::{ColumnType, LayerSchema, RenderedFeature, TileGeom, Value};

pub use mlt_core;
pub use mlt_core::MltError;

/// Which client the MLT encoding is tuned for. Maps onto `mlt-core` encoder profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MltTarget {
    /// `MapLibre GL JS`: no tessellation, no codecs that lose to HTTP compression.
    Web,
    /// `MapLibre Native`: tessellated polygons, every codec.
    Native,
    /// Fewest stored bytes.
    MinSize,
    /// Small binary diffs between builds.
    Diffable,
    /// Quickest encode, larger tiles.
    Fast,
}

impl MltTarget {
    fn config(self) -> EncoderConfig {
        EncoderConfig::from_profile(match self {
            Self::Web => Profile::Web(Network::default()),
            Self::Native => Profile::Native(Network::default()),
            Self::MinSize => Profile::MinSize,
            Self::Diffable => Profile::Diffable,
            Self::Fast => Profile::FastEncoding,
        })
    }
}

/// The output tile format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileFormat {
    Mlt(MltTarget),
    Mvt,
}

/// Encodes tiles for one profile's layer schemas.
#[derive(Debug, Clone)]
pub struct TileEncoder<'s> {
    layers: &'s [LayerSchema],
    format: TileFormat,
    extent: u32,
    shared_dict: bool,
}

impl<'s> TileEncoder<'s> {
    #[must_use]
    pub fn new(layers: &'s [LayerSchema], format: TileFormat, extent: u32) -> Self {
        Self {
            layers,
            format,
            extent,
            shared_dict: false,
        }
    }

    /// Lets the MLT encoder group string columns into shared dictionaries. Off by default:
    /// `mlt-core` 0.26 writes shared-dictionary fields without a presence stream when no value is
    /// missing, which `MapLibre GL JS` 5 rejects ("Currently only optional string fields are
    /// implemented for a struct") and 6 accepts; and on Shortbread they save nothing.
    #[must_use]
    pub fn with_shared_dict(mut self, enabled: bool) -> Self {
        self.shared_dict = enabled;
        self
    }

    /// Encodes one tile. `features` must be sorted by layer (and within a layer, by draw order).
    pub fn encode(&self, features: &[RenderedFeature]) -> Result<Vec<u8>, MltError> {
        let mut out = Vec::new();
        let mut mvt = MvtTileBuilder::new();
        for group in features.chunk_by(|a, b| a.layer == b.layer) {
            let schema = &self.layers[usize::from(group[0].layer.0)];
            let writer = self.write_layer(schema, group)?;
            match self.format {
                TileFormat::Mlt(target) => {
                    out.extend(writer.encode(target.config().with_shared_dict(self.shared_dict))?);
                }
                TileFormat::Mvt => mvt = writer.write_mvt(mvt)?,
            }
        }
        if self.format == TileFormat::Mvt {
            out = mvt.encode();
        }
        Ok(out)
    }

    fn write_layer<'a>(
        &self,
        schema: &'a LayerSchema,
        features: &'a [RenderedFeature],
    ) -> Result<LayerWriter<'a>, MltError> {
        let mut writer = LayerWriter::new(schema.name, self.extent)?;

        // Only columns used in this tile become MLT columns.
        let mut used = vec![false; schema.columns.len()];
        for f in features {
            for (col, _) in f.attrs.iter() {
                used[usize::from(col.0)] = true;
            }
        }
        let mut keys = Vec::with_capacity(schema.columns.len());
        for (def, used) in schema.columns.iter().zip(&used) {
            keys.push(if *used {
                Some(writer.add_property(def.name, prop_kind(def.ty))?)
            } else {
                None
            });
        }

        for f in features {
            let mut fw = match &f.geom {
                TileGeom::Points(points) => {
                    let ty = if points.len() == 1 {
                        GeometryType::Point
                    } else {
                        GeometryType::MultiPoint
                    };
                    let mut fw = writer.feature(ty);
                    fw.points(points.iter().copied().map(coord))?;
                    fw
                }
                TileGeom::Lines(lines) => {
                    let ty = if lines.len() == 1 {
                        GeometryType::LineString
                    } else {
                        GeometryType::MultiLineString
                    };
                    let mut fw = writer.feature(ty);
                    for line in lines {
                        fw.line(line.iter().copied().map(coord))?;
                    }
                    fw
                }
                TileGeom::Polygons(polygons) => {
                    let ty = if polygons.len() == 1 {
                        GeometryType::Polygon
                    } else {
                        GeometryType::MultiPolygon
                    };
                    let mut fw = writer.feature(ty);
                    for rings in polygons {
                        let (exterior, holes) = rings.split_first().expect("polygon has a ring");
                        fw.exterior_ring(exterior.iter().copied().map(coord))?;
                        for hole in holes {
                            fw.hole(hole.iter().copied().map(coord))?;
                        }
                    }
                    fw
                }
            };
            for (col, value) in f.attrs.iter() {
                let key = keys[usize::from(col.0)].expect("column marked used");
                match value {
                    Value::Bool(v) => fw.property(key, *v)?,
                    Value::I32(v) => fw.property(key, *v)?,
                    Value::I64(v) => fw.property(key, *v)?,
                    Value::F64(v) => fw.property(key, *v)?,
                    Value::Str(v) => fw.property(key, &**v)?,
                };
            }
            fw.finish()?;
        }
        Ok(writer)
    }
}

fn prop_kind(ty: ColumnType) -> PropKind {
    match ty {
        ColumnType::Bool => PropKind::Bool,
        ColumnType::I32 => PropKind::I32,
        ColumnType::I64 => PropKind::I64,
        ColumnType::F64 => PropKind::F64,
        ColumnType::Str => PropKind::Str,
    }
}

fn coord([x, y]: [i32; 2]) -> Coord<i32> {
    Coord { x, y }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustile_core::{ColId, ColumnDef, LayerId, TileCoord};

    use super::*;

    const LAYERS: &[LayerSchema] = &[
        LayerSchema {
            name: "pois",
            columns: &[
                ColumnDef::new("name", ColumnType::Str),
                ColumnDef::new("rank", ColumnType::I32),
            ],
        },
        LayerSchema {
            name: "land",
            columns: &[ColumnDef::new("kind", ColumnType::Str)],
        },
    ];

    fn features() -> Vec<RenderedFeature> {
        let tile = TileCoord::new(14, 0, 0);
        let poi = |i: i32| RenderedFeature {
            tile,
            layer: LayerId(0),
            geom: TileGeom::Points(vec![[i * 10, 20]]),
            attrs: Arc::from(vec![
                (ColId(0), Value::from("cafe")),
                (ColId(1), Value::I32(i)),
            ]),
        };
        let mut v: Vec<_> = (0..50).map(poi).collect();
        v.push(RenderedFeature {
            tile,
            layer: LayerId(1),
            geom: TileGeom::Polygons(vec![
                vec![vec![[0, 0], [100, 0], [100, 100], [0, 100]]],
                vec![vec![[200, 200], [300, 200], [300, 300], [200, 300]]],
            ]),
            attrs: Arc::from(vec![(ColId(0), Value::from("forest"))]),
        });
        v
    }

    #[test]
    fn encodes_mlt_and_mvt() {
        let features = features();
        for format in [
            TileFormat::Mlt(MltTarget::Web),
            TileFormat::Mlt(MltTarget::Fast),
            TileFormat::Mvt,
        ] {
            let bytes = TileEncoder::new(LAYERS, format, 4096)
                .encode(&features)
                .unwrap();
            assert_ne!(bytes.len(), 0, "{format:?}");
        }
    }

    #[test]
    fn mlt_output_decodes() {
        let bytes = TileEncoder::new(LAYERS, TileFormat::Mlt(MltTarget::Web), 4096)
            .encode(&features())
            .unwrap();
        let layers = mlt_core::Parser::default().parse_layers(&bytes).unwrap();
        assert_eq!(layers.len(), 2);
    }
}
