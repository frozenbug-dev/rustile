/// The kind of OSM element a [`SourceFeature`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElementKind {
    Node,
    Way,
    Relation,
}

/// What a [`crate::Profile`] sees of an input element: its identity and tags.
///
/// Geometry is built only after the profile asks for it, so elements that produce no features
/// never pay for node lookups.
#[derive(Debug, Clone, Copy)]
pub struct SourceFeature<'a> {
    pub kind: ElementKind,
    pub id: i64,
    pub tags: &'a [(&'a str, &'a str)],
    /// Whether a way's first and last node are the same (always `false` for other kinds).
    pub closed: bool,
}

impl<'a> SourceFeature<'a> {
    #[must_use]
    pub fn tag(&self, key: &str) -> Option<&'a str> {
        self.tags.iter().find(|(k, _)| *k == key).map(|&(_, v)| v)
    }

    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.tag(key).is_some()
    }

    #[must_use]
    pub fn is(&self, key: &str, value: &str) -> bool {
        self.tag(key) == Some(value)
    }

    /// `true` for `yes`, `true` and `1`, as OSM uses them.
    #[must_use]
    pub fn is_truthy(&self, key: &str) -> bool {
        matches!(self.tag(key), Some("yes" | "true" | "1"))
    }

    /// A key that packs kind and id, unique across element kinds.
    #[must_use]
    pub fn source_key(&self) -> u64 {
        let kind = match self.kind {
            ElementKind::Node => 0,
            ElementKind::Way => 1,
            ElementKind::Relation => 2,
        };
        ((self.id as u64) << 2) | kind
    }
}
