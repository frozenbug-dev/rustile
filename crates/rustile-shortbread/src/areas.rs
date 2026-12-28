//! Polygon layers and the labels placed on them.

use rustile_core::{ElementKind, FeatureCollector, SourceFeature};

use crate::{
    area_sort_key, boundary_label_zoom, boundary_labels as bl, bridges, buildings, dam_polygons,
    is_bridge, is_building, is_tunnel, land, names, pier_polygons, sites, street_polygons as sp,
    streets_polygons_labels as spl, tables, water_polygons as wp, water_polygons_labels as wpl,
    zoom_for_area,
};

pub(crate) fn land(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if let Some((kind, min_zoom)) = tables::land_kind(f) {
        out.polygon(land::ID)
            .min_zoom(min_zoom)
            .attr(land::KIND, kind);
    }
}

pub(crate) fn sites(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let kind = match (
        f.tag("amenity"),
        f.tag("leisure"),
        f.tag("military"),
        f.tag("landuse"),
    ) {
        (
            Some(
                v @ ("university" | "college" | "school" | "hospital" | "prison" | "parking"
                | "bicycle_parking"),
            ),
            _,
            _,
            _,
        ) => v,
        (_, Some("sports_centre"), _, _) => "sports_centre",
        (_, _, Some("danger_area"), _) => "danger_area",
        (_, _, _, Some("construction")) => "construction",
        _ => return,
    };
    out.polygon(sites::ID).min_zoom(14).attr(sites::KIND, kind);
}

pub(crate) fn water_polygons(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let (kind, min_zoom) = match (f.tag("natural"), f.tag("waterway"), f.tag("landuse")) {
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
    let area = f.area();
    out.polygon(wp::ID)
        .min_zoom(min_zoom)
        .attr(wp::KIND, kind)
        .attr(wp::WAY_AREA, area);

    if f.has("name") {
        // A label once the water body is about 32 px across.
        let label = out
            .point(wpl::ID)
            .min_zoom(min_zoom.max(zoom_for_area(area, 32.0)))
            .sort_key(area_sort_key(area))
            .attr(wpl::KIND, kind)
            .attr(wpl::WAY_AREA, area);
        names(f, label, [wpl::NAME, wpl::NAME_EN, wpl::NAME_DE]);
    }
}

pub(crate) fn dam_pier_bridge_polygons(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if f.is("waterway", "dam") {
        out.polygon(dam_polygons::ID)
            .min_zoom(12)
            .attr(dam_polygons::KIND, "dam");
    }
    // A closed breakwater or groyne way is a ring-shaped structure unless tagged `area=yes`
    // (see `dam_pier_lines`); a closed pier is an area.
    if let Some(kind @ ("pier" | "breakwater" | "groyne")) = f.tag("man_made")
        && (kind == "pier" || f.kind != ElementKind::Way || f.is("area", "yes"))
    {
        out.polygon(pier_polygons::ID)
            .min_zoom(12)
            .attr(pier_polygons::KIND, kind);
    }
    if f.is("man_made", "bridge") {
        out.polygon(bridges::ID)
            .min_zoom(12)
            .attr(bridges::KIND, "bridge");
    }
}

pub(crate) fn street_polygons(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let (kind, min_zoom) = match (f.tag("highway"), f.tag("area:aeroway")) {
        // Closed pedestrian and service ways are loops unless tagged `area=yes`; multipolygon
        // relations are areas anyway.
        (Some(v @ ("pedestrian" | "service")), _)
            if f.is("area", "yes") || f.kind == ElementKind::Relation =>
        {
            (v, 14)
        }
        (_, Some("runway")) => ("runway", 11),
        (_, Some("taxiway")) => ("taxiway", 13),
        _ => return,
    };
    let (tunnel, bridge) = (is_tunnel(f), is_bridge(f));
    let rank = tables::highway_zoom_rank(kind).map_or(1, |(_, r)| r);
    out.polygon(sp::ID)
        .min_zoom(min_zoom)
        .sort_key(
            crate::layer_tag(f) * 100 + i32::from(bridge) * 50 - i32::from(tunnel) * 50 + rank,
        )
        .attr(sp::KIND, kind)
        .attr(sp::BRIDGE, bridge)
        .attr(sp::RAIL, false)
        .attr(sp::TUNNEL, tunnel)
        .attr(sp::SERVICE, f.tag("service").unwrap_or_default())
        .attr(sp::SURFACE, f.tag("surface").unwrap_or_default());
    if f.has("name") {
        let label = out.point(spl::ID).min_zoom(14).attr(spl::KIND, kind);
        names(f, label, [spl::NAME, spl::NAME_EN, spl::NAME_DE]);
    }
}

/// Keep fractional levels. An absent or unusable measurement must remain distinct from zero.
fn nonnegative(value: &str) -> Option<f64> {
    let n = value.trim().parse::<f64>().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// OSM defaults to metres but also accepts feet and feet with inches.
fn metres(value: &str) -> Option<f64> {
    let value = value.trim();
    if let Some(feet) = value.strip_suffix("ft") {
        return Some(nonnegative(feet)? * 0.3048);
    }
    if let Some((feet, rest)) = value.split_once('\'') {
        let inches = match rest.trim() {
            "" => 0.0,
            s => nonnegative(s.strip_suffix('"')?).filter(|n| *n < 12.0)?,
        };
        return Some(nonnegative(feet)? * 0.3048 + inches * 0.0254);
    }
    nonnegative(value.strip_suffix('m').unwrap_or(value))
}

pub(crate) fn buildings(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if is_building(f) {
        out.polygon(buildings::ID)
            .min_zoom(14)
            .attr(buildings::DUMMY, 1)
            .attr_opt(buildings::HEIGHT, f.tag("height").and_then(metres))
            .attr_opt(buildings::MIN_HEIGHT, f.tag("min_height").and_then(metres))
            .attr_opt(
                buildings::LEVELS,
                f.tag("building:levels").and_then(nonnegative),
            )
            .attr_opt(
                buildings::MIN_LEVEL,
                f.tag("building:min_level").and_then(nonnegative),
            )
            .attr_opt(
                buildings::ROOF_HEIGHT,
                f.tag("roof:height").and_then(metres),
            )
            .attr_opt(
                buildings::ROOF_SHAPE,
                f.tag("roof:shape").map(str::trim).filter(|s| !s.is_empty()),
            );
    }
}

/// Country (`admin_level=2`) and state (`admin_level=4`) labels from boundary relations. Country
/// labels start no earlier than `countries_from`.
pub(crate) fn boundary_labels(
    f: &SourceFeature<'_>,
    out: &mut FeatureCollector,
    countries_from: u8,
) {
    if !f.is("boundary", "administrative") || !f.has("name") {
        return;
    }
    let level = match f.tag("admin_level") {
        Some("2") => 2,
        Some("4") => 4,
        _ => return,
    };
    let area = f.area();
    let mut min_zoom = boundary_label_zoom(level, area);
    if level == 2 {
        min_zoom = min_zoom.max(countries_from);
    }
    let label = out
        .point(bl::ID)
        .min_zoom(min_zoom)
        .sort_key(area_sort_key(area))
        .attr(bl::ADMIN_LEVEL, level)
        .attr(bl::WAY_AREA, area / 1e4);
    names(f, label, [bl::NAME, bl::NAME_EN, bl::NAME_DE]);
}
