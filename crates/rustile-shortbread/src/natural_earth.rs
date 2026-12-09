//! Natural Earth at low zooms: the whole world's ocean, large lakes, country borders and country
//! labels for z0-5, so that an extract does not float in an empty map. Not part of the
//! Shortbread spec, which takes everything from OSM; these features fill Shortbread layers with
//! the same attributes, and OSM takes over from [`OSM_FROM`].
//!
//! Two layers of our own have no OSM counterpart and so go past z5:
//! - `physical_labels`: points for continents, oceans, seas, bays, straits, mountain ranges,
//!   deserts, islands, ...; `kind` from Natural Earth's `featurecla`, shown between its
//!   `min_label` and `max_label` zooms, `rank` its `scalerank` (lower is more important).
//! - `bathymetry`: ocean depth bands, each polygon covering everything at least `depth` metres
//!   deep (200 to 10000), so deeper bands lie on top of shallower ones. Up to
//!   [`BATHYMETRY_MAX_ZOOM`].

use rustile_core::{FeatureCollector, SourceFeature};

use crate::{
    bathymetry as bath, boundaries as b, boundary_label_zoom, boundary_labels as bl, ocean,
    physical_labels as pl, water_polygons as wp,
};

/// The highest zoom filled from Natural Earth.
pub const MAX_ZOOM: u8 = 5;
/// The first zoom of the OSM features that Natural Earth replaces below it.
pub const OSM_FROM: u8 = MAX_ZOOM + 1;
/// The highest zoom of `bathymetry`: the 10m data is about z6 detail, and stopping much earlier
/// makes the ocean suddenly flat.
pub const BATHYMETRY_MAX_ZOOM: u8 = 8;

/// The Natural Earth files read (file stems, also used as source names). 110m covers z0-1, 50m
/// z2-3 and 10m z4-5.
pub const SOURCES: &[&str] = &[
    "ne_110m_ocean",
    "ne_50m_ocean",
    "ne_10m_ocean",
    "ne_110m_lakes",
    "ne_50m_lakes",
    "ne_110m_admin_0_boundary_lines_land",
    "ne_50m_admin_0_boundary_lines_land",
    "ne_10m_admin_0_boundary_lines_land",
    "ne_50m_admin_0_countries",
    "ne_10m_geography_regions_polys",
    "ne_10m_geography_marine_polys",
    "ne_10m_bathymetry_K_200",
    "ne_10m_bathymetry_J_1000",
    "ne_10m_bathymetry_I_2000",
    "ne_10m_bathymetry_H_3000",
    "ne_10m_bathymetry_G_4000",
    "ne_10m_bathymetry_F_5000",
    "ne_10m_bathymetry_E_6000",
    "ne_10m_bathymetry_D_7000",
    "ne_10m_bathymetry_C_8000",
    "ne_10m_bathymetry_B_9000",
    "ne_10m_bathymetry_A_10000",
];

/// The zooms a Natural Earth scale is used for.
fn scale_zooms(source: &str) -> (u8, u8) {
    if source.starts_with("ne_110m") {
        (0, 1)
    } else if source.starts_with("ne_50m") {
        (2, 3)
    } else {
        (4, MAX_ZOOM)
    }
}

/// Emits the features of a Natural Earth source; `false` when `f` is not from one.
pub(crate) fn process(f: &SourceFeature<'_>, out: &mut FeatureCollector) -> bool {
    let Some(table) = f.source.strip_prefix("ne_") else {
        return false;
    };
    if table.starts_with("10m_geography_") {
        physical_label(f, out);
        return true;
    }
    if table.starts_with("10m_bathymetry_") {
        if let Some(depth) = f.tag("depth").and_then(|d| d.parse::<i64>().ok()) {
            out.polygon(bath::ID)
                .zooms(0, BATHYMETRY_MAX_ZOOM)
                .sort_key(i32::try_from(depth).unwrap_or(i32::MAX))
                .attr(bath::DEPTH, depth);
        }
        return true;
    }
    let (lo, hi) = scale_zooms(f.source);
    // Natural Earth's own `min_zoom`: the first zoom a feature is meant to be shown at.
    let lo = lo.max(
        f.tag("min_zoom")
            .and_then(|z| z.parse::<f64>().ok())
            .map_or(0, |z| z.ceil().clamp(0.0, 14.0) as u8),
    );
    if table.ends_with("_admin_0_countries") {
        country_label(f, out);
        return true;
    }
    if lo > hi {
        return true;
    }
    if table.ends_with("_ocean") {
        out.polygon(ocean::ID).zooms(lo, hi);
    } else if table.ends_with("_lakes") && lo <= 3 {
        let kind = if f.is("featurecla", "Reservoir") {
            "reservoir"
        } else {
            "water"
        };
        // OSM water polygons start at z4.
        out.polygon(wp::ID)
            .zooms(lo, hi.min(3))
            .attr(wp::KIND, kind)
            .attr(wp::WAY_AREA, f.area());
    } else if table.ends_with("_boundary_lines_land") {
        let disputed = match f.tag("featurecla") {
            Some(c) if c.starts_with("International boundary") => false,
            Some(c)
                if c.starts_with("Disputed")
                    || c.starts_with("Indefinite")
                    || c.starts_with("Line of control") =>
            {
                true
            }
            // Lease and overlay limits are not borders.
            _ => return true,
        };
        out.line(b::ID)
            .zooms(lo, hi)
            .sort_key(-2)
            .attr(b::ADMIN_LEVEL, 2)
            .attr(b::MARITIME, false)
            .attr(b::DISPUTED, disputed);
    }
    true
}

/// A country label at Natural Earth's label point, with the same zoom rule as OSM's.
fn country_label(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if !f.is("featurecla", "Admin-0 country") {
        return;
    }
    let area = f.area();
    let min_zoom = boundary_label_zoom(2, area);
    if min_zoom > MAX_ZOOM {
        return;
    }
    out.point(bl::ID)
        .zooms(min_zoom, MAX_ZOOM)
        .sort_key(crate::area_sort_key(area))
        .attr(bl::ADMIN_LEVEL, 2)
        .attr(bl::WAY_AREA, area / 1e4)
        .attr_opt(bl::NAME, f.tag("name"))
        .attr_opt(bl::NAME_EN, f.tag("name_en"))
        .attr_opt(bl::NAME_DE, f.tag("name_de"));
}

/// A label for a region or marine area polygon, at a point inside it.
fn physical_label(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let Some(kind) = f.tag("featurecla").and_then(physical_kind) else {
        return;
    };
    let zoom = |key: &str, default: f64| {
        f.tag(key)
            .and_then(|z| z.parse::<f64>().ok())
            .unwrap_or(default)
            .floor()
            .clamp(0.0, 14.0) as u8
    };
    let (lo, hi) = (zoom("min_label", 0.0), zoom("max_label", 14.0));
    if lo > hi {
        return;
    }
    let rank = f
        .tag("scalerank")
        .and_then(|r| r.parse::<i64>().ok())
        .unwrap_or(10);
    let name_en = f.tag("name_en").filter(|n| !n.is_empty());
    // Natural Earth's `name` is sometimes upper case ("SOUTH AMERICA"); `name_en` is not.
    let name = name_en.or_else(|| f.tag("name")).filter(|n| !n.is_empty());
    let Some(name) = name else {
        return;
    };
    out.point(pl::ID)
        .zooms(lo, hi)
        .sort_key(i32::try_from(rank).unwrap_or(i32::MAX))
        .attr(pl::KIND, kind)
        .attr(pl::NAME, name)
        .attr_opt(pl::NAME_EN, name_en)
        .attr_opt(pl::NAME_DE, f.tag("name_de").filter(|n| !n.is_empty()))
        .attr(pl::RANK, rank);
}

/// The `kind` of a Natural Earth region or marine area class.
fn physical_kind(featurecla: &str) -> Option<&'static str> {
    Some(match featurecla {
        "Continent" => "continent",
        "ocean" => "ocean",
        "sea" => "sea",
        "gulf" => "gulf",
        "bay" => "bay",
        "strait" => "strait",
        "channel" => "channel",
        "sound" => "sound",
        "lagoon" => "lagoon",
        "fjord" => "fjord",
        "inlet" => "inlet",
        "reef" => "reef",
        "river" => "river",
        "generic" => "water",
        "Range/mtn" => "mountain_range",
        "Foothills" => "foothills",
        "Plateau" => "plateau",
        "Desert" => "desert",
        "Tundra" => "tundra",
        "Plain" | "Lowland" => "plain",
        "Basin" | "Depression" => "basin",
        "Valley" | "Gorge" => "valley",
        "Wetlands" => "wetland",
        "Delta" => "delta",
        "Island" => "island",
        "Island group" => "island_group",
        "Peninsula" | "Pen/cape" => "peninsula",
        "Isthmus" => "isthmus",
        "Coast" => "coast",
        "Lake" => "lake",
        "Geoarea" => "region",
        _ => return None,
    })
}
