//! `rustile diff`: compares two archives layer by layer, to check a profile against a reference
//! build (such as Planetiler's Shortbread output).
//!
//! Tiles are not matched feature by feature: clipping, simplification and merging differ between
//! tools. Instead each archive is summarised per layer (zoom range, features and vertices per
//! zoom, geometry types, columns and their values) and the summaries are compared.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use rustile_mlt::mlt_core::{PropValue, geo_types::Geometry};

use crate::inspect::{for_each_tile, vertices};

/// Columns with more distinct values than this are summarised by count only (names, refs).
const MAX_VALUES: usize = 64;
/// Feature counts within this ratio of each other are not reported.
const RATIO_TOLERANCE: f64 = 0.05;
/// Nor are differences smaller than this many features.
const MIN_DIFFERENCE: usize = 10;
/// At most this many lines per list in the report.
const MAX_LINES: usize = 12;

#[derive(Default)]
struct Value {
    /// Features with this value at the detail zoom.
    count: usize,
    min_zoom: u8,
}

struct Column {
    kinds: BTreeSet<&'static str>,
    min_zoom: u8,
    /// Features with a value at the detail zoom.
    non_null: usize,
    /// `None` once there are more than [`MAX_VALUES`] distinct values.
    values: Option<HashMap<String, Value>>,
}

#[derive(Default)]
struct Layer {
    /// Features and vertices per zoom.
    zooms: BTreeMap<u8, (usize, usize)>,
    /// Features per geometry type at the detail zoom.
    geometry: BTreeMap<&'static str, usize>,
    columns: BTreeMap<String, Column>,
}

#[derive(Default)]
struct Summary {
    layers: BTreeMap<String, Layer>,
}

fn summarize(path: &Path, detail_zoom: u8) -> Result<Summary> {
    let mut summary = Summary::default();
    for_each_tile(path, |coord, _, _, layers| {
        let z = coord.z();
        let detail = z == detail_zoom;
        for tile_layer in layers {
            let layer = summary
                .layers
                .entry(tile_layer.name().to_owned())
                .or_default();
            let entry = layer.zooms.entry(z).or_default();
            entry.0 += tile_layer.feature_count();
            for feature in tile_layer.features() {
                entry.1 += vertices(feature.geometry());
                if detail {
                    *layer
                        .geometry
                        .entry(geometry_type(feature.geometry()))
                        .or_default() += 1;
                }
                for (name, value) in tile_layer.property_names().iter().zip(feature.properties()) {
                    let Some((kind, text)) = describe(value) else {
                        continue;
                    };
                    let column = layer.columns.entry(name.clone()).or_insert_with(|| Column {
                        kinds: BTreeSet::new(),
                        min_zoom: z,
                        non_null: 0,
                        values: Some(HashMap::new()),
                    });
                    column.kinds.insert(kind);
                    column.min_zoom = column.min_zoom.min(z);
                    if detail {
                        column.non_null += 1;
                    }
                    if let Some(values) = &mut column.values {
                        if !values.contains_key(&text) && values.len() == MAX_VALUES {
                            column.values = None;
                            continue;
                        }
                        let v = values.entry(text).or_insert(Value {
                            count: 0,
                            min_zoom: z,
                        });
                        v.min_zoom = v.min_zoom.min(z);
                        if detail {
                            v.count += 1;
                        }
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(summary)
}

fn geometry_type(geometry: &Geometry<i32>) -> &'static str {
    match geometry {
        Geometry::Point(_) => "Point",
        Geometry::MultiPoint(_) => "MultiPoint",
        Geometry::LineString(_) => "LineString",
        Geometry::MultiLineString(_) => "MultiLineString",
        Geometry::Polygon(_) => "Polygon",
        Geometry::MultiPolygon(_) => "MultiPolygon",
        _ => "other",
    }
}

/// A normalised kind (MVT and MLT name integer widths differently) and the value as text, or
/// `None` for a null.
fn describe(value: &PropValue) -> Option<(&'static str, String)> {
    Some(match value {
        PropValue::Bool(v) => ("bool", v.as_ref()?.to_string()),
        PropValue::I8(v) => ("int", v.as_ref()?.to_string()),
        PropValue::U8(v) => ("int", v.as_ref()?.to_string()),
        PropValue::I32(v) => ("int", v.as_ref()?.to_string()),
        PropValue::U32(v) => ("int", v.as_ref()?.to_string()),
        PropValue::I64(v) => ("int", v.as_ref()?.to_string()),
        PropValue::U64(v) => ("int", v.as_ref()?.to_string()),
        PropValue::F32(v) => ("float", v.as_ref()?.to_string()),
        PropValue::F64(v) => ("float", v.as_ref()?.to_string()),
        PropValue::Str(v) => ("str", v.as_ref()?.to_string()),
    })
}

/// Whether two counts differ enough to report.
fn differs(a: usize, b: usize) -> bool {
    let (lo, hi) = (a.min(b), a.max(b));
    hi - lo >= MIN_DIFFERENCE && (lo as f64) < (hi as f64) * (1.0 - RATIO_TOLERANCE)
}

fn ratio(a: usize, b: usize) -> String {
    if b == 0 {
        "new".to_owned()
    } else {
        format!("{:.2}x", a as f64 / b as f64)
    }
}

fn zoom_range(layer: &Layer) -> String {
    match (layer.zooms.keys().next(), layer.zooms.keys().last()) {
        (Some(lo), Some(hi)) => format!("z{lo}-{hi}"),
        _ => "-".to_owned(),
    }
}

/// Compares archive `a` against reference `b` and returns the report.
pub(crate) fn diff(a_path: &Path, b_path: &Path, detail_zoom: u8) -> Result<String> {
    let a = summarize(a_path, detail_zoom)?;
    let b = summarize(b_path, detail_zoom)?;
    let mut out = format!(
        "A: {}\nB: {}\n(values and geometry types counted at z{detail_zoom}; \
         counts within {:.0}% or {MIN_DIFFERENCE} features are not shown)\n",
        a_path.display(),
        b_path.display(),
        RATIO_TOLERANCE * 100.0,
    );
    let only = |x: &Summary, y: &Summary| -> Vec<String> {
        x.layers
            .keys()
            .filter(|k| !y.layers.contains_key(*k))
            .cloned()
            .collect()
    };
    let (only_a, only_b) = (only(&a, &b), only(&b, &a));
    if !only_a.is_empty() {
        let _ = writeln!(out, "\nlayers only in A: {}", only_a.join(", "));
    }
    if !only_b.is_empty() {
        let _ = writeln!(out, "\nlayers only in B: {}", only_b.join(", "));
    }
    let mut same = Vec::new();
    for (name, la) in &a.layers {
        let Some(lb) = b.layers.get(name) else {
            continue;
        };
        let report = compare_layer(la, lb);
        if report.is_empty() {
            same.push(name.as_str());
        } else {
            let _ = write!(out, "\n== {name}\n{report}");
        }
    }
    if !same.is_empty() {
        let _ = writeln!(out, "\nno differences: {}", same.join(", "));
    }
    Ok(out)
}

fn compare_layer(a: &Layer, b: &Layer) -> String {
    let mut out = String::new();
    let (ra, rb) = (zoom_range(a), zoom_range(b));
    if ra != rb {
        let _ = writeln!(out, "  zooms: {ra} vs {rb}");
    }
    let zooms: BTreeSet<u8> = a.zooms.keys().chain(b.zooms.keys()).copied().collect();
    let mut rows = Vec::new();
    for z in zooms {
        let (fa, va) = a.zooms.get(&z).copied().unwrap_or_default();
        let (fb, vb) = b.zooms.get(&z).copied().unwrap_or_default();
        if differs(fa, fb) || differs(va, vb) {
            rows.push(format!(
                "    z{z:<2} features {fa:>9} vs {fb:<9} ({})  vertices {va:>10} vs {vb:<10} ({})",
                ratio(fa, fb),
                ratio(va, vb)
            ));
        }
    }
    if !rows.is_empty() {
        out += "  per zoom:\n";
        for row in &rows {
            let _ = writeln!(out, "{row}");
        }
    }
    let kinds: BTreeSet<&str> = a
        .geometry
        .keys()
        .chain(b.geometry.keys())
        .copied()
        .collect();
    let geometry: Vec<String> = kinds
        .into_iter()
        .filter_map(|k| {
            let (ga, gb) = (
                a.geometry.get(k).copied().unwrap_or(0),
                b.geometry.get(k).copied().unwrap_or(0),
            );
            differs(ga, gb).then(|| format!("{k} {ga} vs {gb}"))
        })
        .collect();
    if !geometry.is_empty() {
        let _ = writeln!(out, "  geometry: {}", geometry.join(", "));
    }
    for (name, ca) in &a.columns {
        match b.columns.get(name) {
            None => {
                let _ = writeln!(out, "  column {name}: only in A (from z{})", ca.min_zoom);
            }
            Some(cb) => out += &compare_column(name, ca, cb),
        }
    }
    for (name, cb) in &b.columns {
        if !a.columns.contains_key(name) {
            let _ = writeln!(out, "  column {name}: only in B (from z{})", cb.min_zoom);
        }
    }
    out
}

fn compare_column(name: &str, a: &Column, b: &Column) -> String {
    let mut out = String::new();
    let mut facts = Vec::new();
    if a.kinds != b.kinds {
        facts.push(format!("type {:?} vs {:?}", a.kinds, b.kinds));
    }
    if a.min_zoom != b.min_zoom {
        facts.push(format!("from z{} vs z{}", a.min_zoom, b.min_zoom));
    }
    if differs(a.non_null, b.non_null) {
        facts.push(format!(
            "set on {} vs {} ({})",
            a.non_null,
            b.non_null,
            ratio(a.non_null, b.non_null)
        ));
    }
    if !facts.is_empty() {
        let _ = writeln!(out, "  column {name}: {}", facts.join(", "));
    }
    let (Some(va), Some(vb)) = (&a.values, &b.values) else {
        if a.values.is_some() != b.values.is_some() {
            let _ = writeln!(
                out,
                "  column {name}: {} distinct values in A, {} in B",
                a.values
                    .as_ref()
                    .map_or(format!(">{MAX_VALUES}"), |v| v.len().to_string()),
                b.values
                    .as_ref()
                    .map_or(format!(">{MAX_VALUES}"), |v| v.len().to_string()),
            );
        }
        return out;
    };
    let mut keys: Vec<&String> = va.keys().chain(vb.keys()).collect();
    keys.sort();
    keys.dedup();
    let (mut only_a, mut only_b, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for key in keys {
        match (va.get(key), vb.get(key)) {
            (Some(x), None) => {
                only_a.push((x.count, format!("{key} ({}, z{}+)", x.count, x.min_zoom)));
            }
            (None, Some(y)) => {
                only_b.push((y.count, format!("{key} ({}, z{}+)", y.count, y.min_zoom)));
            }
            (Some(x), Some(y)) => {
                let mut parts = Vec::new();
                if differs(x.count, y.count) {
                    parts.push(format!(
                        "{} vs {} ({})",
                        x.count,
                        y.count,
                        ratio(x.count, y.count)
                    ));
                }
                if x.min_zoom != y.min_zoom {
                    parts.push(format!("from z{} vs z{}", x.min_zoom, y.min_zoom));
                }
                if !parts.is_empty() {
                    let weight = x.count.abs_diff(y.count).max(1);
                    changed.push((weight, format!("{key}: {}", parts.join(", "))));
                }
            }
            (None, None) => {}
        }
    }
    for (label, mut list) in [
        ("values only in A", only_a),
        ("values only in B", only_b),
        ("values that differ", changed),
    ] {
        if list.is_empty() {
            continue;
        }
        list.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)));
        let more = list.len().saturating_sub(MAX_LINES);
        let shown: Vec<String> = list.into_iter().take(MAX_LINES).map(|(_, s)| s).collect();
        let _ = write!(out, "  column {name}, {label}: {}", shown.join("; "));
        if more > 0 {
            let _ = write!(out, "; and {more} more");
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_only_meaningful_differences() {
        assert!(!differs(100, 104)); // within 5%
        assert!(!differs(3, 9)); // fewer than 10 features apart
        assert!(differs(100, 120));
        assert!(differs(0, 10));
        assert_eq!(
            describe(&PropValue::I32(Some(2))),
            Some(("int", "2".into()))
        );
        assert_eq!(
            describe(&PropValue::I64(Some(2))),
            Some(("int", "2".into()))
        );
        assert_eq!(describe(&PropValue::Str(None)), None);
    }
}
