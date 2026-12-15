/// Index of a layer in [`crate::Profile::layers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u8);

/// Index of a column in [`LayerSchema::columns`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ColId(pub u16);

/// The type of an attribute column. Fixed per layer, so every tile shares one column layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColumnType {
    Bool,
    I32,
    I64,
    F64,
    Str,
}

#[derive(Debug, Clone, Copy)]
pub struct ColumnDef {
    pub name: &'static str,
    pub ty: ColumnType,
}

impl ColumnDef {
    #[must_use]
    pub const fn new(name: &'static str, ty: ColumnType) -> Self {
        Self { name, ty }
    }
}

/// The name and columns of an output layer.
#[derive(Debug, Clone, Copy)]
pub struct LayerSchema {
    /// Lowest zoom advertised for this layer, clamped to the archive range.
    pub min_zoom: u8,
    /// Coordinate resolution of the layer in its tiles. Most layers use [`crate::EXTENT`];
    /// detailed z15 geometry needs a finer grid to stay straight when overzoomed.
    pub extent: u32,
    pub name: &'static str,
    pub columns: &'static [ColumnDef],
}
