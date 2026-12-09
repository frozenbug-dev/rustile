//! Feature model, `Profile` trait, tile math and configuration.

mod feature;
mod profile;
mod schema;
mod source;
mod tile;
mod value;

pub use feature::{Attr, EmittedFeature, FeatureCollector, GeomKind, RenderedFeature, TileGeom};
pub use profile::Profile;
pub use schema::{ColId, ColumnDef, ColumnType, LayerId, LayerSchema};
pub use source::{ElementKind, SourceFeature};
pub use tile::{TileCoord, WorldPoint, lon_lat_to_world};
pub use value::Value;

/// Tile extent (coordinate resolution inside a tile), as used by MVT and MLT.
pub const EXTENT: u32 = 4096;
