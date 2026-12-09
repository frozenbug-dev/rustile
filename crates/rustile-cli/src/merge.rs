//! Merging features with equal attributes inside a tile (see `Profile::merge`).

use std::collections::HashMap;

use rustile_core::{LayerId, RenderedFeature, TileGeom, encode_attrs};
use rustile_geom::{merge_lines, simplify_polygons, union_polygons};

/// Merges the features of one tile, sorted by layer, for the layers `merge` selects at the tile's
/// zoom, which also gives the layer's tolerance (tile units). Lines with equal attributes are
/// joined end to end, the joins simplified, and lines shorter than `min_size` (tile units)
/// dropped; polygons with equal attributes are unioned into one multipolygon, simplified, and
/// rings with an area under `min_size` squared dropped; points are left alone.
///
/// Rendering skips its size filter for merged features, so this is where small pieces go: only
/// after they had the chance to join their neighbours.
pub(crate) fn merge_tile(
    features: Vec<RenderedFeature>,
    min_size: f64,
    merge: impl Fn(LayerId) -> Option<f64>,
) -> Vec<RenderedFeature> {
    if !features.iter().any(|f| merge(f.layer).is_some()) {
        return features;
    }
    let mut out = Vec::with_capacity(features.len());
    let mut features = features.into_iter().peekable();
    while let Some(first) = features.next() {
        let layer = first.layer;
        let Some(tolerance) = merge(layer) else {
            out.push(first);
            continue;
        };
        // Groups of this layer by (geometry kind, attributes), in order of first appearance.
        let mut groups: Vec<RenderedFeature> = Vec::new();
        let mut index: HashMap<(u8, Vec<u8>), usize> = HashMap::new();
        let mut key = Vec::new();
        let mut next = Some(first);
        while let Some(feature) = next.take() {
            let kind = match feature.geom {
                TileGeom::Points(_) => {
                    groups.push(feature);
                    next = features.next_if(|f| f.layer == layer);
                    continue;
                }
                TileGeom::Lines(_) => 1,
                TileGeom::Polygons(_) => 2,
            };
            key.clear();
            encode_attrs(&feature.attrs, &mut key);
            if let Some(&i) = index.get(&(kind, key.clone())) {
                match (&mut groups[i].geom, feature.geom) {
                    (TileGeom::Lines(a), TileGeom::Lines(b)) => a.extend(b),
                    (TileGeom::Polygons(a), TileGeom::Polygons(b)) => a.extend(b),
                    _ => unreachable!("groups are keyed by geometry kind"),
                }
            } else {
                index.insert((kind, key.clone()), groups.len());
                groups.push(feature);
            }
            next = features.next_if(|f| f.layer == layer);
        }
        for mut group in groups {
            match &mut group.geom {
                TileGeom::Lines(lines) => {
                    let mut merged = merge_lines(std::mem::take(lines), tolerance);
                    merged.retain(|line| line_length(line) >= min_size);
                    *lines = merged;
                }
                TileGeom::Polygons(polygons) => {
                    let unioned = union_polygons(std::mem::take(polygons));
                    *polygons = simplify_polygons(unioned, tolerance, min_size * min_size);
                }
                TileGeom::Points(_) => {}
            }
            if !group_is_empty(&group.geom) {
                out.push(group);
            }
        }
    }
    out
}

fn line_length(line: &[[i32; 2]]) -> f64 {
    line.windows(2)
        .map(|w| f64::from(w[1][0] - w[0][0]).hypot(f64::from(w[1][1] - w[0][1])))
        .sum()
}

fn group_is_empty(geom: &TileGeom) -> bool {
    match geom {
        TileGeom::Points(p) => p.is_empty(),
        TileGeom::Lines(l) => l.is_empty(),
        TileGeom::Polygons(p) => p.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustile_core::{ColId, TileCoord, Value};

    use super::*;

    fn feature(layer: u8, kind: &str, geom: TileGeom) -> RenderedFeature {
        RenderedFeature {
            tile: TileCoord::new(5, 1, 1),
            layer: LayerId(layer),
            geom,
            attrs: Arc::from(vec![(ColId(0), Value::Str(kind.into()))]),
        }
    }

    #[test]
    fn merges_selected_layers_by_attributes() {
        let line = |a: [i32; 2], b: [i32; 2]| TileGeom::Lines(vec![vec![a, b]]);
        let square = |x: i32| TileGeom::Polygons(vec![vec![vec![[x, 0], [x + 1, 0], [x, 1]]]]);
        let features = vec![
            feature(0, "forest", square(0)),
            feature(0, "park", square(5)),
            feature(0, "forest", square(10)),
            feature(1, "primary", line([0, 0], [5, 0])),
            feature(1, "primary", line([5, 0], [9, 0])),
            feature(1, "primary", TileGeom::Points(vec![[1, 1]])),
            feature(2, "x", square(0)),
            feature(2, "x", square(3)),
        ];
        let merged = merge_tile(features, 0.0, |l| (l.0 < 2).then_some(0.0));
        let summary: Vec<(u8, String, usize)> = merged
            .iter()
            .map(|f| {
                let parts = match &f.geom {
                    TileGeom::Points(p) => p.len(),
                    TileGeom::Lines(l) => l.len(),
                    TileGeom::Polygons(p) => p.len(),
                };
                let Value::Str(kind) = &f.attrs[0].1 else {
                    unreachable!()
                };
                (f.layer.0, kind.to_string(), parts)
            })
            .collect();
        assert_eq!(
            summary,
            [
                (0, "forest".into(), 2),
                (0, "park".into(), 1),
                (1, "primary".into(), 1),
                (1, "primary".into(), 1),
                (2, "x".into(), 1),
                (2, "x".into(), 1),
            ]
        );
        assert_eq!(
            merged[2].geom,
            TileGeom::Lines(vec![vec![[0, 0], [5, 0], [9, 0]]])
        );
    }

    #[test]
    fn filters_by_size_after_merging() {
        // Three 4-unit pieces of one road join into 12 units and survive a 10-unit minimum;
        // a lone 4-unit road does not.
        let line = |a: [i32; 2], b: [i32; 2]| TileGeom::Lines(vec![vec![a, b]]);
        let features = vec![
            feature(0, "primary", line([0, 0], [4, 0])),
            feature(0, "primary", line([4, 0], [8, 0])),
            feature(0, "primary", line([8, 0], [12, 0])),
            feature(0, "track", line([0, 5], [4, 5])),
        ];
        let merged = merge_tile(features, 10.0, |_| Some(0.0));
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].geom,
            TileGeom::Lines(vec![vec![[0, 0], [4, 0], [8, 0], [12, 0]]])
        );
    }
}
