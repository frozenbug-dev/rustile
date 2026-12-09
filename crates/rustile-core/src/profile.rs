use crate::{FeatureCollector, LayerSchema, SourceFeature};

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
}
