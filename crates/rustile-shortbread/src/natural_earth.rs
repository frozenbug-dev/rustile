//! Natural Earth at low zooms: the whole world's ocean, large lakes, country borders and country
//! labels for z0-5, so that an extract does not float in an empty map. Not part of the
//! Shortbread spec, which takes everything from OSM; these features fill Shortbread layers with
//! the same attributes, and OSM takes over from [`OSM_FROM`].

use rustile_core::{FeatureCollector, SourceFeature};

use crate::{
    boundaries as b, boundary_label_zoom, boundary_labels as bl, ocean, water_polygons as wp,
};

/// The highest zoom filled from Natural Earth.
pub const MAX_ZOOM: u8 = 5;
/// The first zoom of the OSM features that Natural Earth replaces below it.
pub const OSM_FROM: u8 = MAX_ZOOM + 1;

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
