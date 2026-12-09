/// The kind of OSM element a [`SourceFeature`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElementKind {
    Node,
    Way,
    Relation,
    /// A feature from a non-OSM source such as a shapefile; see [`SourceFeature::source`].
    Shape,
}

/// Measurements of a source element's geometry, computed on first use.
pub trait SourceGeometry {
    /// Area in square Web Mercator meters (`0` for non-areas).
    fn area(&self) -> f64;
    /// Length in Web Mercator meters (`0` for points).
    fn length(&self) -> f64;
}

/// [`SourceGeometry`] of elements without extent, such as nodes.
#[derive(Debug, Clone, Copy)]
pub struct NoGeometry;

impl SourceGeometry for NoGeometry {
    fn area(&self) -> f64 {
        0.0
    }
    fn length(&self) -> f64 {
        0.0
    }
}

/// A relation an element is a member of.
#[derive(Debug, Clone, Copy)]
pub struct RelationRef<'a> {
    pub id: i64,
    /// The member's role in the relation.
    pub role: &'a str,
    pub tags: &'a [(Box<str>, Box<str>)],
}

impl<'a> RelationRef<'a> {
    #[must_use]
    pub fn tag(&self, key: &str) -> Option<&'a str> {
        self.tags
            .iter()
            .find(|(k, _)| &**k == key)
            .map(|(_, v)| &**v)
    }

    #[must_use]
    pub fn is(&self, key: &str, value: &str) -> bool {
        self.tag(key) == Some(value)
    }
}

/// What a [`crate::Profile`] sees of an input element: identity, tags, parent relations and
/// (lazily) geometry measurements.
///
/// Geometry is built only after the profile asks for it, so elements that produce no features
/// never pay for node lookups.
#[derive(Clone, Copy)]
pub struct SourceFeature<'a> {
    /// Name of the source: `"osm"`, or the name of another source (e.g. `"water_polygons"`).
    pub source: &'a str,
    pub kind: ElementKind,
    pub id: i64,
    pub tags: &'a [(&'a str, &'a str)],
    /// Whether the element is an area candidate: a closed way, or a multipolygon relation.
    pub closed: bool,
    /// Relations this element is a member of (only those the reader keeps).
    pub relations: &'a [RelationRef<'a>],
    pub geometry: &'a dyn SourceGeometry,
}

impl std::fmt::Debug for SourceFeature<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceFeature")
            .field("source", &self.source)
            .field("kind", &self.kind)
            .field("id", &self.id)
            .field("tags", &self.tags)
            .field("closed", &self.closed)
            .field("relations", &self.relations)
            .finish_non_exhaustive()
    }
}

impl<'a> SourceFeature<'a> {
    /// An OSM feature without parent relations or geometry, as for tests.
    #[must_use]
    pub fn new(kind: ElementKind, id: i64, tags: &'a [(&'a str, &'a str)], closed: bool) -> Self {
        Self {
            source: "osm",
            kind,
            id,
            tags,
            closed,
            relations: &[],
            geometry: &NoGeometry,
        }
    }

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

    /// Area in square Web Mercator meters.
    #[must_use]
    pub fn area(&self) -> f64 {
        self.geometry.area()
    }

    /// Length in Web Mercator meters.
    #[must_use]
    pub fn length(&self) -> f64 {
        self.geometry.length()
    }

    /// A key that packs kind and id, unique across element kinds.
    #[must_use]
    pub fn source_key(&self) -> u64 {
        let kind = match self.kind {
            ElementKind::Node => 0,
            ElementKind::Way => 1,
            ElementKind::Relation => 2,
            ElementKind::Shape => 3,
        };
        ((self.id as u64) << 2) | kind
    }
}
