//! The [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 profile.
//!
//! Covers every layer except `ocean`, which comes from osmdata water polygons rather than OSM
//! elements. Areas are closed ways and `multipolygon` relations alike; country and state
//! boundaries come from `boundary` relations. Optionally, Natural Earth fills z0-5 for the whole
//! world (see [`natural_earth`]), with two layers of our own: `physical_labels` (continents,
//! seas, mountain ranges, ...) and `bathymetry`. A third, `land_cover`, is filled by the pipeline.
//! A fourth, `timezones`, holds
//! [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder) polygons
//! when they are given (see [`TIMEZONES`]). Six draw ski pistes and golf courses in detail (see
//! `sports.rs`). Five more hold the interiors of buildings, when asked
//! for (see [`Shortbread::indoor`]).

use rustile_core::{
    ColId, ColumnDef, ColumnType as T, ElementKind, FeatureCollector, LayerId, LayerSchema,
    Profile, SourceFeature,
};

mod areas;
mod importance;
mod indoor;
mod lines;
pub mod natural_earth;
mod points;
mod sports;
mod tables;

pub use importance::Importance;
pub use indoor::{INTERIOR_LAYERS, InteriorLayer, building_id, indoor_building, is_building};

/// Declares a layer module with its id, column ids and schema. Layers start at z0 on the usual grid
/// unless a minimum zoom and an extent follow the columns.
macro_rules! layer {
    ($module:ident, $id:literal, $name:literal, [$($cols:tt)*]) => {
        layer!($module, $id, $name, [$($cols)*], 0, rustile_core::EXTENT);
    };
    ($module:ident, $id:literal, $name:literal, [$($col:ident = $col_name:literal : $ty:ident),* $(,)?], $min_zoom:expr, $extent:expr) => {
        pub mod $module {
            use super::*;
            pub const ID: LayerId = LayerId($id);
            layer!(@cols 0u16, $($col,)*);
            pub const SCHEMA: LayerSchema = LayerSchema {
                min_zoom: $min_zoom,
                extent: $extent,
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

layer!(ocean, 0, "ocean", []);
layer!(land, 1, "land", [KIND = "kind": Str]);
layer!(sites, 2, "sites", [KIND = "kind": Str]);
layer!(water_polygons, 3, "water_polygons", [KIND = "kind": Str, WAY_AREA = "way_area": F64]);
layer!(water_polygons_labels, 4, "water_polygons_labels", [
    KIND = "kind": Str,
    WAY_AREA = "way_area": F64,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
]);
layer!(water_lines, 5, "water_lines", [
    KIND = "kind": Str,
    TUNNEL = "tunnel": Bool,
    BRIDGE = "bridge": Bool,
]);
layer!(water_lines_labels, 6, "water_lines_labels", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    TUNNEL = "tunnel": Bool,
    BRIDGE = "bridge": Bool,
]);
layer!(dam_lines, 7, "dam_lines", [KIND = "kind": Str]);
layer!(dam_polygons, 8, "dam_polygons", [KIND = "kind": Str]);
layer!(pier_lines, 9, "pier_lines", [KIND = "kind": Str]);
layer!(pier_polygons, 10, "pier_polygons", [KIND = "kind": Str]);
layer!(boundaries, 11, "boundaries", [
    ADMIN_LEVEL = "admin_level": I32,
    MARITIME = "maritime": Bool,
    DISPUTED = "disputed": Bool,
]);
layer!(boundary_labels, 12, "boundary_labels", [
    ADMIN_LEVEL = "admin_level": I32,
    WAY_AREA = "way_area": F64,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
]);
layer!(street_polygons, 13, "street_polygons", [
    KIND = "kind": Str,
    BRIDGE = "bridge": Bool,
    RAIL = "rail": Bool,
    SERVICE = "service": Str,
    SURFACE = "surface": Str,
    TUNNEL = "tunnel": Bool,
]);
layer!(streets_polygons_labels, 14, "streets_polygons_labels", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
]);
layer!(streets, 15, "streets", [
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
    CONSTRUCTION = "construction": Str,
]);
layer!(street_labels, 16, "street_labels", [
    KIND = "kind": Str,
    REF = "ref": Str,
    REF_ROWS = "ref_rows": I32,
    REF_COLS = "ref_cols": I32,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    TUNNEL = "tunnel": Bool,
]);
layer!(street_labels_points, 17, "street_labels_points", [
    KIND = "kind": Str,
    REF = "ref": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
]);
layer!(bridges, 18, "bridges", [KIND = "kind": Str]);
layer!(buildings, 19, "buildings", [
    DUMMY = "dummy": I32,
    HEIGHT = "height": F64,
    MIN_HEIGHT = "min_height": F64,
    LEVELS = "levels": F64,
    MIN_LEVEL = "min_level": F64,
    ROOF_HEIGHT = "roof_height": F64,
    ROOF_SHAPE = "roof_shape": Str,
]);
layer!(aerialways, 20, "aerialways", [
    KIND = "kind": Str,
    // Not in Shortbread.
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
]);
layer!(ferries, 21, "ferries", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
]);
layer!(public_transport, 22, "public_transport", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    IATA = "iata": Str,
]);
layer!(pois, 23, "pois", [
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
    // Not in Shortbread: 0-100, see [`importance`].
    IMPORTANCE = "importance": I32,
    // Not in Shortbread: the lowest floor of a POI that `indoor_points` has as well, only with
    // [`Shortbread::indoor`] and at its zoom.
    LEVEL = "level": F64,
]);
layer!(place_labels, 24, "place_labels", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    POPULATION = "population": I64,
    // Not in Shortbread: 0-100, only with [`Shortbread::importance`].
    IMPORTANCE = "importance": I32,
]);
layer!(addresses, 25, "addresses", [HOUSENAME = "housename": Str, HOUSENUMBER = "housenumber": Str]);
// Not in Shortbread: Natural Earth only (see [`natural_earth`]).
layer!(physical_labels, 26, "physical_labels", [
    KIND = "kind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    RANK = "rank": I64,
]);
layer!(bathymetry, 27, "bathymetry", [DEPTH = "depth": I64]);
// Not in Shortbread: satellite land cover, which the pipeline copies from another tile archive
// (`--land-cover`) without asking the profile. `kind` shares its values with `land` where both
// have one, and adds `glacier` and `water`.
layer!(land_cover, 28, "land_cover", [KIND = "kind": Str]);
// Not in Shortbread: time zone polygons, for looking up a place's time zone (`--timezones`).
layer!(timezones, 29, "timezones", [TZID = "tzid": Str]);
// Not in Shortbread: ski pistes and golf courses (see `sports.rs`).
layer!(piste_areas, 30, "piste_areas", [KIND = "kind": Str, DIFFICULTY = "difficulty": Str]);
layer!(piste_lines, 31, "piste_lines", [
    KIND = "kind": Str,
    DIFFICULTY = "difficulty": Str,
    NAME = "name": Str,
    REF = "ref": Str,
]);
layer!(golf_areas, 32, "golf_areas", [KIND = "kind": Str]);
layer!(golf_holes, 33, "golf_holes", [REF = "ref": Str, NAME = "name": Str, PAR = "par": I32]);
layer!(golf_pins, 34, "golf_pins", [REF = "ref": Str]);
layer!(golf_labels, 35, "golf_labels", [REF = "ref": Str, NAME = "name": Str, PAR = "par": I32]);
// Not in Shortbread: interiors, only with [`Shortbread::indoor`] (see [`indoor`]).
// `building` is the [`building_id`] around the feature, which the pipeline adds.
layer!(indoor_areas, 36, "indoor_areas", [
    KIND = "kind": Str,
    ROOM = "room": Str,
    NAME = "name": Str,
    REF = "ref": Str,
    LEVEL = "level": F64,
    BUILDING = "building": F64,
], INDOOR_ZOOM, INDOOR_EXTENT);
layer!(indoor_lines, 37, "indoor_lines", [
    KIND = "kind": Str,
    CONVEYING = "conveying": Str,
    LEVEL = "level": F64,
    BUILDING = "building": F64,
], INDOOR_ZOOM, INDOOR_EXTENT);
layer!(indoor_points, 38, "indoor_points", [
    KIND = "kind": Str,
    SUBKIND = "subkind": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    REF = "ref": Str,
    LEVEL = "level": F64,
    BUILDING = "building": F64,
], INDOOR_ZOOM, INDOOR_EXTENT);
layer!(indoor_labels, 39, "indoor_labels", [
    KIND = "kind": Str,
    ROOM = "room": Str,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    REF = "ref": Str,
    LEVEL = "level": F64,
    BUILDING = "building": F64,
], INDOOR_ZOOM, INDOOR_EXTENT);
// The buildings with an interior, filled by the pipeline (see [`indoor_building`]).
layer!(indoor_buildings, 40, "indoor_buildings", [
    BUILDING = "building": F64,
    NAME = "name": Str,
    NAME_EN = "name_en": Str,
    NAME_DE = "name_de": Str,
    LEVELS = "levels": Str,
], INDOOR_ZOOM, INDOOR_EXTENT);

/// The only zoom of the indoor layers.
pub const INDOOR_ZOOM: u8 = 15;

/// About 0.1 m per unit at z15 in Europe: walls stay straight when overzoomed.
const INDOOR_EXTENT: u32 = 2 * rustile_core::EXTENT;

/// How many layers at the end of [`LAYERS`] are only there with [`Shortbread::indoor`].
const INDOOR_LAYERS: usize = 5;

/// The layer IDs below this count belong to the basemap.
pub const BASE_LAYERS: usize = LAYERS.len() - INDOOR_LAYERS;

/// The highest zoom of `land_cover`: from the next one, OSM fills all but the smallest `land`
/// kinds.
pub const LAND_COVER_MAX_ZOOM: u8 = 10;

const LAYERS: &[LayerSchema] = &[
    ocean::SCHEMA,
    land::SCHEMA,
    sites::SCHEMA,
    water_polygons::SCHEMA,
    water_polygons_labels::SCHEMA,
    water_lines::SCHEMA,
    water_lines_labels::SCHEMA,
    dam_lines::SCHEMA,
    dam_polygons::SCHEMA,
    pier_lines::SCHEMA,
    pier_polygons::SCHEMA,
    boundaries::SCHEMA,
    boundary_labels::SCHEMA,
    street_polygons::SCHEMA,
    streets_polygons_labels::SCHEMA,
    streets::SCHEMA,
    street_labels::SCHEMA,
    street_labels_points::SCHEMA,
    bridges::SCHEMA,
    buildings::SCHEMA,
    aerialways::SCHEMA,
    ferries::SCHEMA,
    public_transport::SCHEMA,
    pois::SCHEMA,
    place_labels::SCHEMA,
    addresses::SCHEMA,
    physical_labels::SCHEMA,
    bathymetry::SCHEMA,
    land_cover::SCHEMA,
    timezones::SCHEMA,
    piste_areas::SCHEMA,
    piste_lines::SCHEMA,
    golf_areas::SCHEMA,
    golf_holes::SCHEMA,
    golf_pins::SCHEMA,
    golf_labels::SCHEMA,
    indoor_areas::SCHEMA,
    indoor_lines::SCHEMA,
    indoor_points::SCHEMA,
    indoor_labels::SCHEMA,
    indoor_buildings::SCHEMA,
];

/// The source name of timezone-boundary-builder's time zone polygons, one shape per IANA zone with
/// its name in `tzid`.
pub const TIMEZONES: &str = "timezones";

/// The Shortbread v1.0 profile.
#[derive(Debug, Default)]
pub struct Shortbread {
    /// Natural Earth sources fill z0-5 (ocean, lakes, country borders and labels); the OSM and
    /// osmdata features they replace start at [`natural_earth::OSM_FROM`].
    pub natural_earth: bool,
    /// Ranks places and POIs that have a `wikidata` tag. Without it only the area of a POI does.
    pub importance: Option<Importance>,
    /// Adds the interiors of buildings at [`INDOOR_ZOOM`]: `indoor_areas`, `indoor_lines`,
    /// `indoor_points`, `indoor_labels` and `indoor_buildings`, and `level` in `pois`. The
    /// profile leaves out `building` and `indoor_buildings`, which take more than one element.
    pub indoor: bool,
    /// Skip the basemap in standalone builds. Street geometry comes from the CLI street stage.
    pub standalone: bool,
}

impl Shortbread {
    /// The first zoom of world-scale OSM features (the ocean, country borders and labels).
    fn world_from(&self) -> u8 {
        if self.natural_earth {
            natural_earth::OSM_FROM
        } else {
            0
        }
    }
}

impl Profile for Shortbread {
    fn name(&self) -> &'static str {
        "shortbread"
    }

    fn layers(&self) -> &[LayerSchema] {
        if self.indoor {
            LAYERS
        } else {
            &LAYERS[..BASE_LAYERS]
        }
    }

    fn keep_relation(&self, tags: &[(&str, &str)]) -> bool {
        let tag = |k: &str| tags.iter().find(|(key, _)| *key == k).map(|&(_, v)| v);
        match tag("type") {
            Some("multipolygon") => true,
            Some("boundary") => {
                matches!(tag("boundary"), Some("administrative" | "disputed"))
                    || tables::is_reserve(tag)
            }
            Some("route") => sports::is_piste_route(tag),
            _ => false,
        }
    }

    /// Below z14, merge features whose attributes repeat a lot: areas by kind, line networks.
    /// Not `water_polygons` (`way_area` differs per feature), labels and points.
    fn merge(&self, layer: LayerId, zoom: u8) -> Option<f64> {
        const MERGED: [LayerId; 18] = [
            ocean::ID,
            bathymetry::ID,
            land::ID,
            sites::ID,
            water_lines::ID,
            dam_lines::ID,
            dam_polygons::ID,
            pier_lines::ID,
            pier_polygons::ID,
            boundaries::ID,
            street_polygons::ID,
            streets::ID,
            street_labels::ID,
            bridges::ID,
            aerialways::ID,
            ferries::ID,
            piste_areas::ID,
            piste_lines::ID,
        ];
        if !MERGED.contains(&layer) {
            return None;
        }
        // Land cover dominates low-zoom tiles; about 1 px is invisible once neighbouring
        // polygons are fused (tilemaker's Shortbread config uses about the same).
        if zoom < 13 && (layer == land::ID || layer == sites::ID) || layer == bathymetry::ID {
            Some(1.0)
        } else {
            Some(0.1)
        }
    }

    fn process(&self, f: &SourceFeature<'_>, out: &mut FeatureCollector) {
        if self.standalone && (!self.indoor || f.source != "osm") {
            return;
        }
        if natural_earth::process(f, out) {
            return;
        }
        match f.source {
            "simplified_water_polygons" => {
                out.polygon(ocean::ID).zooms(self.world_from(), 9);
                return;
            }
            "water_polygons" => {
                out.polygon(ocean::ID).min_zoom(10);
                return;
            }
            TIMEZONES => {
                // At every zoom: a client overzooms a source only past its maximum zoom, not a
                // layer that stops earlier.
                if let Some(tzid) = f.tag("tzid") {
                    out.polygon(timezones::ID).attr(timezones::TZID, tzid);
                }
                return;
            }
            _ => {}
        }
        // Elements that are areas: closed ways and assembled relations. Ways that are only
        // multipolygon outlines (untagged except for `area`) produce nothing on their own.
        let is_area = f.closed && !f.is("area", "no");
        let is_boundary_relation = f.kind == ElementKind::Relation && f.is("type", "boundary");

        if self.indoor && !is_boundary_relation {
            indoor::indoor(f, is_area, out);
        }
        if self.standalone {
            return;
        }
        if is_boundary_relation {
            areas::boundary_labels(f, out, self.world_from());
            if tables::is_reserve(|k| f.tag(k)) {
                points::pois(f, out, self.importance.as_ref(), false);
            }
            return;
        }
        sports::pistes(f, is_area, out);
        sports::golf(f, is_area, out);
        if f.kind == ElementKind::Node {
            let poi = points::pois(f, out, self.importance.as_ref(), self.indoor);
            points::public_transport(f, out);
            points::place_labels(f, out, self.importance.as_ref());
            points::street_labels_points(f, out);
            if !poi {
                points::addresses(f, out);
            }
            return;
        }
        if is_area {
            areas::land(f, out);
            areas::sites(f, out);
            areas::water_polygons(f, out);
            areas::dam_pier_bridge_polygons(f, out);
            areas::street_polygons(f, out);
            areas::buildings(f, out);
            let poi = points::pois(f, out, self.importance.as_ref(), self.indoor);
            points::public_transport(f, out);
            if !poi {
                points::addresses(f, out);
            }
        }
        if f.kind == ElementKind::Way {
            lines::streets(f, out);
            lines::street_labels(f, out);
            lines::water_lines(f, out);
            lines::dam_pier_lines(f, out);
            lines::boundaries(f, out, self.world_from());
            lines::aerialways(f, out);
            lines::ferries(f, out);
        }
    }
}

/// Adds `name`, `name_en` and `name_de` from `name`, `name:en` and `name:de`.
fn names(
    f: &SourceFeature<'_>,
    feature: &mut rustile_core::EmittedFeature,
    [name, en, de]: [ColId; 3],
) {
    feature
        .attr_opt(name, f.tag("name"))
        .attr_opt(en, f.tag("name:en"))
        .attr_opt(de, f.tag("name:de"));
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

/// The first zoom of a country (`admin_level` 2) or state (4) label, by area in square Web
/// Mercator meters.
fn boundary_label_zoom(level: i32, area: f64) -> u8 {
    let km2 = area / 1e6;
    match level {
        2 if km2 >= 2e6 => 2,
        _ if km2 >= 7e5 => 3,
        _ if km2 >= 1e5 => 4,
        _ => 5,
    }
}

/// Lowest zoom at which an area of `area_m2` square meters spans `px` pixels (square root).
fn zoom_for_area(area_m2: f64, px: f64) -> u8 {
    const WORLD_METERS: f64 = 40_075_016.685_578_49;
    let side = area_m2.sqrt();
    (0..=14u8)
        .find(|&z| side / (WORLD_METERS / (256.0 * f64::from(1u32 << z))) >= px)
        .unwrap_or(14)
}

/// A descending sort key from an area: larger areas first.
fn area_sort_key(area_m2: f64) -> i32 {
    -(area_m2.sqrt().min(8_000_000.0) as i32)
}

#[cfg(test)]
mod tests;
