//! The [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 profile.
//!
//! M1 covers OSM nodes and ways for `land`, `water_polygons`, `water_lines`, `streets`,
//! `buildings`, `pois` and `place_labels`. Multipolygon relations, POIs from areas, `way_area`,
//! ocean/land polygons and the remaining layers come in M2.

use rustile_core::{
    ColId, ColumnDef, ColumnType as T, ElementKind, FeatureCollector, LayerId, LayerSchema,
    Profile, SourceFeature,
};

mod tables;

/// Declares a layer module with its id, column ids and schema.
macro_rules! layer {
    ($module:ident, $id:literal, $name:literal, [$($col:ident = $col_name:literal : $ty:ident),* $(,)?]) => {
        pub mod $module {
            use super::*;
            pub const ID: LayerId = LayerId($id);
            layer!(@cols 0u16, $($col,)*);
            pub const SCHEMA: LayerSchema = LayerSchema {
                name: $name,
                columns: &[$(ColumnDef::new($col_name, T::$ty)),*],
            };
        }
    };
    (@cols $n:expr, $col:ident, $($rest:ident,)*) => {
        pub const $col: ColId = ColId($n);
        layer!(@cols $n + 1, $($rest,)*);
    };
    (@cols $n:expr,) => {};
}

layer!(land, 0, "land", [KIND = "kind": Str]);
layer!(water_polygons, 1, "water_polygons", [KIND = "kind": Str]);
layer!(water_lines, 2, "water_lines", [
    KIND = "kind": Str,
    TUNNEL = "tunnel": Bool,
    BRIDGE = "bridge": Bool,
]);
layer!(streets, 3, "streets", [
    KIND = "kind": Str,
    LINK = "link": Bool,
    RAIL = "rail": Bool,
    TUNNEL = "tunnel": Bool,
    BRIDGE = "bridge": Bool,
    ONEWAY = "oneway": Bool,
    ONEWAY_REVERSE = "oneway_reverse": Bool,
    TRACKTYPE = "tracktype": Str,
    SURFACE = "surface": Str,
    SERVICE = "service": Str,
    BICYCLE = "bicycle": Str,
    HORSE = "horse": Str,
]);
layer!(buildings, 4, "buildings", [DUMMY = "dummy": I32]);
layer!(pois, 5, "pois", [
    AMENITY = "amenity": Str,
    LEISURE = "leisure": Str,
    TOURISM = "tourism": Str,
    SHOP = "shop": Str,
    MAN_MADE = "man_made": Str,
    HISTORIC = "historic": Str,
    EMERGENCY = "emergency": Str,
    HIGHWAY = "highway": Str,
    OFFICE = "office": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    HOUSENAME = "housename": Str,
    HOUSENUMBER = "housenumber": Str,
    CUISINE = "cuisine": Str,
    SPORT = "sport": Str,
    VENDING = "vending": Str,
    INFORMATION = "information": Str,
    TOWER_TYPE = "tower:type": Str,
    RELIGION = "religion": Str,
    DENOMINATION = "denomination": Str,
    RECYCLING_GLASS_BOTTLES = "recycling:glass_bottles": Bool,
    RECYCLING_PAPER = "recycling:paper": Bool,
    RECYCLING_CLOTHES = "recycling:clothes": Bool,
    RECYCLING_SCRAP_METAL = "recycling:scrap_metal": Bool,
    ATM = "atm": Bool,
]);
layer!(place_labels, 6, "place_labels", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    POPULATION = "population": I64,
]);

const LAYERS: &[LayerSchema] = &[
    land::SCHEMA,
    water_polygons::SCHEMA,
    water_lines::SCHEMA,
    streets::SCHEMA,
    buildings::SCHEMA,
    pois::SCHEMA,
    place_labels::SCHEMA,
];

/// The Shortbread v1.0 profile.
#[derive(Debug, Default, Clone, Copy)]
pub struct Shortbread;

impl Profile for Shortbread {
    fn name(&self) -> &'static str {
        "shortbread"
    }

    fn layers(&self) -> &[LayerSchema] {
        LAYERS
    }

    fn process(&self, f: &SourceFeature<'_>, out: &mut FeatureCollector) {
        match f.kind {
            ElementKind::Node => {
                process_pois(f, out);
                process_place_labels(f, out);
            }
            ElementKind::Way => {
                if f.closed {
                    process_land(f, out);
                    process_water_polygons(f, out);
                    process_buildings(f, out);
                }
                process_streets(f, out);
                process_water_lines(f, out);
            }
            ElementKind::Relation => {}
        }
    }
}

fn is_tunnel(f: &SourceFeature<'_>) -> bool {
    matches!(f.tag("tunnel"), Some("yes" | "building_passage")) || f.is("covered", "yes")
}

fn is_bridge(f: &SourceFeature<'_>) -> bool {
    matches!(
        f.tag("bridge"),
        Some(
            "yes"
                | "viaduct"
                | "boardwalk"
                | "cantilever"
                | "covered"
                | "low_water_crossing"
                | "movable"
                | "trestle"
        )
    )
}

fn layer_tag(f: &SourceFeature<'_>) -> i32 {
    f.tag("layer")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(0)
        .clamp(-10, 10)
}

fn process_land(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if let Some((kind, min_zoom)) = tables::land_kind(f) {
        out.polygon(land::ID)
            .min_zoom(min_zoom)
            .attr(land::KIND, kind);
    }
}

fn process_water_polygons(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let kind = match (f.tag("natural"), f.tag("waterway"), f.tag("landuse")) {
        (Some("glacier"), _, _) => ("glacier", 4),
        (Some("water"), _, _) if f.is("water", "river") => ("river", 4),
        (Some("water"), _, _) => ("water", 4),
        (_, Some("riverbank"), _) => ("river", 4),
        (_, Some("dock"), _) => ("dock", 10),
        (_, Some("canal"), _) => ("canal", 10),
        (_, _, Some("reservoir")) => ("reservoir", 4),
        (_, _, Some("basin")) => ("basin", 4),
        _ => return,
    };
    out.polygon(water_polygons::ID)
        .min_zoom(kind.1)
        .attr(water_polygons::KIND, kind.0);
}

fn process_water_lines(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let min_zoom = match f.tag("waterway") {
        Some("canal" | "river") => 9,
        Some("stream" | "ditch") => 14,
        _ => return,
    };
    let kind = f.tag("waterway").unwrap_or_default();
    out.line(water_lines::ID)
        .min_zoom(min_zoom)
        .sort_key(layer_tag(f))
        .attr(water_lines::KIND, kind)
        .attr(water_lines::TUNNEL, is_tunnel(f))
        .attr(water_lines::BRIDGE, is_bridge(f));
}

fn process_buildings(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if f.has("building") && !f.is("building", "no") {
        out.polygon(buildings::ID)
            .min_zoom(14)
            .attr(buildings::DUMMY, 1);
    }
}

fn process_streets(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    use streets as s;
    if f.is("area", "yes") {
        return;
    }
    let (kind, link, rail, min_zoom, rank) = if let Some(highway) = f.tag("highway") {
        let (kind, link) = match highway.strip_suffix("_link") {
            Some(base @ ("motorway" | "trunk" | "primary" | "secondary" | "tertiary")) => {
                (base, true)
            }
            _ => (highway, false),
        };
        let Some((min_zoom, rank)) = tables::highway_zoom_rank(kind) else {
            return;
        };
        (kind, link, false, min_zoom, rank)
    } else if let Some(railway) = f.tag("railway") {
        let min_zoom = match railway {
            "rail" | "narrow_gauge" if f.has("service") => 10,
            "rail" | "narrow_gauge" => 8,
            "tram" | "light_rail" | "funicular" | "subway" | "monorail" => 10,
            _ => return,
        };
        (railway, false, true, min_zoom, 15)
    } else if let Some(aeroway) = f.tag("aeroway") {
        let min_zoom = match aeroway {
            "runway" => 11,
            "taxiway" => 13,
            _ => return,
        };
        (aeroway, false, false, min_zoom, 1)
    } else {
        return;
    };

    let (tunnel, bridge) = (is_tunnel(f), is_bridge(f));
    let oneway = !rail && matches!(f.tag("oneway"), Some("yes" | "1" | "true" | "-1"));
    let oneway_reverse = !rail && f.is("oneway", "-1");
    let z_order = layer_tag(f) * 100 + i32::from(bridge) * 50 - i32::from(tunnel) * 50 + rank;

    out.line(s::ID)
        .min_zoom(min_zoom)
        .sort_key(z_order)
        .attr(s::KIND, kind)
        .attr(s::RAIL, rail)
        .attr_from(s::LINK, link, 11)
        .attr_from(s::TUNNEL, tunnel, 11)
        .attr_from(s::BRIDGE, bridge, 11)
        .attr_opt_from(s::TRACKTYPE, f.tag("tracktype"), 11)
        .attr_from(s::SURFACE, f.tag("surface").unwrap_or_default(), 11)
        .attr_opt_from(s::SERVICE, f.tag("service"), 11)
        .attr_from(s::ONEWAY, oneway, 14)
        .attr_from(s::ONEWAY_REVERSE, oneway_reverse, 14)
        .attr_from(s::BICYCLE, f.tag("bicycle").unwrap_or_default(), 14)
        .attr_from(s::HORSE, f.tag("horse").unwrap_or_default(), 14);
}

fn process_pois(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    use pois as p;
    let base: Vec<(ColId, &str)> = tables::POI_KEYS
        .iter()
        .filter_map(|&(key, col, values)| {
            f.tag(key).filter(|v| values.contains(v)).map(|v| (col, v))
        })
        .collect();
    if base.is_empty() {
        return;
    }
    let feature = out.point(p::ID).min_zoom(14);
    for (col, value) in base {
        feature.attr(col, value);
    }
    feature
        .attr_opt(p::NAME, f.tag("name"))
        .attr_opt(p::NAME_EN, f.tag("name:en"))
        .attr_opt(p::NAME_DE, f.tag("name:de"))
        .attr_opt(p::HOUSENAME, f.tag("addr:housename"))
        .attr_opt(p::HOUSENUMBER, f.tag("addr:housenumber"));

    let amenity = f.tag("amenity");
    if matches!(
        amenity,
        Some("restaurant" | "fast_food" | "pub" | "bar" | "cafe")
    ) {
        feature.attr_opt(p::CUISINE, f.tag("cuisine"));
    }
    if matches!(f.tag("leisure"), Some("pitch" | "sports_centre")) {
        feature.attr_opt(p::SPORT, f.tag("sport"));
    }
    match amenity {
        Some("vending_machine") => {
            feature.attr_opt(p::VENDING, f.tag("vending"));
        }
        Some("place_of_worship") => {
            feature
                .attr_opt(p::RELIGION, f.tag("religion"))
                .attr_opt(p::DENOMINATION, f.tag("denomination"));
        }
        Some("recycling") => {
            feature
                .attr(
                    p::RECYCLING_GLASS_BOTTLES,
                    f.is("recycling:glass_bottles", "yes"),
                )
                .attr(p::RECYCLING_PAPER, f.is("recycling:paper", "yes"))
                .attr(p::RECYCLING_CLOTHES, f.is("recycling:clothes", "yes"))
                .attr(
                    p::RECYCLING_SCRAP_METAL,
                    f.is("recycling:scrap_metal", "yes"),
                );
        }
        Some("bank") => {
            feature.attr(p::ATM, f.is("atm", "yes"));
        }
        _ => {}
    }
    if f.is("tourism", "information") {
        feature.attr_opt(p::INFORMATION, f.tag("information"));
    }
    if f.is("man_made", "tower") {
        feature.attr_opt(p::TOWER_TYPE, f.tag("tower:type"));
    }
}

fn process_place_labels(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    use place_labels as pl;
    let Some(place) = f.tag("place") else {
        return;
    };
    let settlement = matches!(place, "city" | "town" | "village" | "hamlet");
    let (kind, min_zoom, default_population) = match (place, f.tag("capital")) {
        (_, Some("yes")) if settlement => ("capital", 4, tables::default_population(place)),
        (_, Some("4")) if settlement => ("state_capital", 4, tables::default_population(place)),
        ("city", _) => ("city", 6, 100_000),
        ("town", _) => ("town", 7, 5_000),
        ("village" | "neighbourhood", _) => (place, 10, 100),
        ("hamlet", _) => ("hamlet", 10, 50),
        ("suburb", _) => ("suburb", 10, 1_000),
        ("quarter", _) => ("quarter", 10, 500),
        ("isolated_dwelling" | "farm", _) => (place, 10, 5),
        ("island" | "locality", _) => (place, 10, 0),
        _ => return,
    };
    let population = f
        .tag("population")
        .and_then(|p| p.replace([',', ' ', '.'], "").parse::<i64>().ok())
        .unwrap_or(default_population);
    out.point(pl::ID)
        .min_zoom(min_zoom)
        .sort_key(-(population.min(8_000_000) as i32))
        .attr(pl::KIND, kind)
        .attr_opt(pl::NAME, f.tag("name"))
        .attr_opt(pl::NAME_EN, f.tag("name:en"))
        .attr_opt(pl::NAME_DE, f.tag("name:de"))
        .attr(pl::POPULATION, population);
}

#[cfg(test)]
mod tests {
    use rustile_core::{GeomKind, Value};

    use super::*;

    fn run(
        kind: ElementKind,
        closed: bool,
        tags: &[(&str, &str)],
    ) -> Vec<rustile_core::EmittedFeature> {
        let mut out = FeatureCollector::new(14);
        let f = SourceFeature {
            kind,
            id: 1,
            tags,
            closed,
        };
        Shortbread.process(&f, &mut out);
        out.drain().collect()
    }

    #[test]
    fn motorway_link_is_street_with_link() {
        let fs = run(
            ElementKind::Way,
            false,
            &[("highway", "motorway_link"), ("bridge", "yes")],
        );
        assert_eq!(fs.len(), 1);
        assert_eq!(fs[0].layer, streets::ID);
        assert_eq!(fs[0].min_zoom, 5);
        let attrs: Vec<_> = fs[0].attrs_at(11).collect();
        assert!(attrs.contains(&(streets::KIND, Value::from("motorway"))));
        assert!(attrs.contains(&(streets::LINK, Value::Bool(true))));
        assert!(attrs.contains(&(streets::BRIDGE, Value::Bool(true))));
        assert!(!fs[0].attrs_at(10).any(|(c, _)| c == streets::LINK));
    }

    #[test]
    fn closed_building_way_is_polygon() {
        let fs = run(ElementKind::Way, true, &[("building", "yes")]);
        assert_eq!(fs.len(), 1);
        assert_eq!(
            (fs[0].layer, fs[0].kind),
            (buildings::ID, GeomKind::Polygon)
        );
        assert!(run(ElementKind::Way, false, &[("building", "yes")]).is_empty());
    }

    #[test]
    fn cafe_node_is_poi() {
        let fs = run(
            ElementKind::Node,
            false,
            &[("amenity", "cafe"), ("name", "Bar"), ("cuisine", "coffee")],
        );
        assert_eq!(fs.len(), 1);
        let attrs: Vec<_> = fs[0].attrs_at(14).collect();
        assert!(attrs.contains(&(pois::CUISINE, Value::from("coffee"))));
        assert!(run(ElementKind::Node, false, &[("amenity", "parking_space")]).is_empty());
    }

    #[test]
    fn layer_ids_match_schema_order() {
        for (i, layer) in LAYERS.iter().enumerate() {
            assert!(!layer.name.is_empty(), "{i}");
        }
        assert_eq!(LAYERS[usize::from(place_labels::ID.0)].name, "place_labels");
        assert_eq!(pois::SCHEMA.columns[usize::from(pois::ATM.0)].name, "atm");
    }
}
