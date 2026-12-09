//! Feature model, `Profile` trait, tile math and configuration.

mod codec;
mod feature;
mod profile;
mod progress;
mod schema;
mod source;
mod tile;
mod value;

pub use codec::{DecodeError, decode_feature, encode_attrs, encode_feature};
pub use feature::{Attr, EmittedFeature, FeatureCollector, GeomKind, RenderedFeature, TileGeom};
pub use profile::Profile;
pub use progress::Progress;
pub use schema::{ColId, ColumnDef, ColumnType, LayerId, LayerSchema};
pub use source::{ElementKind, NoGeometry, RelationRef, SourceFeature, SourceGeometry};
pub use tile::{TileCoord, WorldPoint, lon_lat_to_world};
pub use value::Value;

/// Tile extent (coordinate resolution inside a tile), as used by MVT and MLT.
pub const EXTENT: u32 = 4096;
