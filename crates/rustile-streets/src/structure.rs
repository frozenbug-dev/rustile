//! Vertical ordering of streets, including below-grade roads without a tunnel tag, and the
//! surface material that travels with it into junctions.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StructureKind {
    #[default]
    Ground,
    Bridge,
    Tunnel,
    Covered,
}

impl StructureKind {
    pub fn tag(self) -> Option<&'static str> {
        match self {
            Self::Ground => None,
            Self::Bridge => Some("bridge"),
            Self::Tunnel => Some("tunnel"),
            Self::Covered => Some("covered"),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Structure {
    pub kind: StructureKind,
    pub subtype: Option<Box<str>>,
    /// OSM stacking order, clamped to the reference profile's range.
    pub layer: i8,
    /// The OSM `surface` value, such as `asphalt` or `sett`.
    pub surface: Option<Box<str>>,
}

impl Structure {
    pub fn read(tags: &[(&str, &str)]) -> Self {
        let get = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|p| p.1);
        let layer = get("layer")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0)
            .clamp(-5, 5) as i8;
        let surface = get("surface").filter(|v| !v.is_empty()).map(Box::from);
        for (key, kind) in [
            ("bridge", StructureKind::Bridge),
            ("tunnel", StructureKind::Tunnel),
        ] {
            if let Some(value) = get(key).filter(|v| !matches!(*v, "no" | "")) {
                return Self {
                    kind,
                    subtype: (value != "yes").then(|| value.into()),
                    layer,
                    surface,
                };
            }
        }
        // An open footway can keep the subway's layer up to a street crossing.
        // Only a tagged tunnel defines the underground part of a walking route.
        let kind = if get("covered") == Some("yes") {
            StructureKind::Covered
        } else if layer < 0
            && !matches!(
                get("highway"),
                Some("sidewalk" | "footway" | "pedestrian" | "path" | "steps" | "bridleway")
            )
            && get("tunnel") != Some("no")
            && matches!(get("cutting"), None | Some("no"))
        {
            StructureKind::Tunnel
        } else {
            StructureKind::Ground
        };
        Self {
            kind,
            subtype: None,
            layer,
            surface,
        }
    }

    /// Keep a structure only where all arms share it. A portal or abutment
    /// connects to a surface road and takes the highest adjoining layer.
    pub(crate) fn shared<'a>(mut arms: impl Iterator<Item = &'a Self>) -> Self {
        let Some(first) = arms.next() else {
            return Self::default();
        };
        let mut result = first.clone();
        for arm in arms {
            if arm.kind != result.kind {
                result.kind = StructureKind::Ground;
                result.subtype = None;
            }
            if arm.subtype != result.subtype {
                result.subtype = None;
            }
            if arm.surface != result.surface {
                result.surface = None;
            }
            result.layer = result.layer.max(arm.layer);
        }
        result
    }

    /// A positive or negative layer can be implicit on a bridge or tunnel.
    /// Covered streets remain at street level unless tagged otherwise.
    pub(crate) fn level(&self) -> i8 {
        match self.kind {
            StructureKind::Bridge if self.layer == 0 => 1,
            StructureKind::Tunnel if self.layer == 0 => -1,
            _ => self.layer,
        }
    }
}
