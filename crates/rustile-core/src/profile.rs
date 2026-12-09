use crate::{FeatureCollector, LayerId, LayerSchema, SourceFeature};

/// Turns source elements into tile features. Implemented in Rust; called from many threads.
pub trait Profile: Send + Sync {
    /// Short name, written into the archive metadata.
    fn name(&self) -> &'static str;

    /// Output layers; [`crate::LayerId`] indexes into this slice.
    fn layers(&self) -> &[LayerSchema];

    /// Emits zero or more features for `feature` into `out`.
    fn process(&self, feature: &SourceFeature<'_>, out: &mut FeatureCollector);

    /// Which OSM relations to keep. Kept relations of `type=multipolygon` or `type=boundary` are
    /// assembled into areas and processed; all kept relations are visible to their member ways
    /// through [`SourceFeature::relations`].
    fn keep_relation(&self, tags: &[(&str, &str)]) -> bool {
        tags.contains(&("type", "multipolygon"))
    }

    /// Whether features of `layer` with equal attributes are merged in tiles of `zoom`, and how
    /// coarsely: `Some(tolerance)` in pixels (a tile is 256 px wide). Lines are joined end to
    /// end and the joined lines simplified with it; polygons are unioned into one multipolygon,
    /// then every ring is simplified with it. Feature order inside the layer then follows each
    /// group's first feature. Default: never.
    fn merge(&self, layer: LayerId, zoom: u8) -> Option<f64> {
        let _ = (layer, zoom);
        None
    }
}
