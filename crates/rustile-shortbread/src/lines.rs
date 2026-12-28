//! Line layers.

use rustile_core::{FeatureCollector, SourceFeature};

use crate::{
    aerialways, boundaries as b, dam_lines, ferries, is_bridge, is_tunnel, layer_tag, names,
    pier_lines, street_labels as sl, streets as s, tables, water_lines as wl,
    water_lines_labels as wll,
};

pub(crate) fn streets(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if f.is("area", "yes") {
        return;
    }
    let mut construction = None;
    let (kind, link, rail, min_zoom, rank) = if let Some(highway) = f.tag("highway") {
        let (kind, link) = match highway.strip_suffix("_link") {
            Some(base @ ("motorway" | "trunk" | "primary" | "secondary" | "tertiary")) => {
                (base, true)
            }
            _ => (highway, false),
        };
        if kind == "construction" {
            // Keep the future class separate so styles never mistake it for an open road.
            construction = f.tag("construction");
            let future = construction.unwrap_or_default();
            let class = future.strip_suffix("_link").unwrap_or(future);
            let zoom = match class {
                "motorway" | "trunk" | "primary" => 9,
                "secondary" | "tertiary" => 12,
                _ => 13,
            };
            (kind, class != future, false, zoom, 9)
        } else {
            let Some((min_zoom, rank)) = tables::highway_zoom_rank(kind) else {
                return;
            };
            (kind, link, false, min_zoom, rank)
        }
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
        .attr_from(s::HORSE, f.tag("horse").unwrap_or_default(), 14)
        .attr_opt(s::CONSTRUCTION, construction);
}

pub(crate) fn street_labels(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if f.is("area", "yes") || !(f.has("name") || f.has("ref")) {
        return;
    }
    let (kind, min_zoom) = if let Some(highway) = f.tag("highway") {
        let Some(z) = tables::street_label_zoom(highway) else {
            return;
        };
        (highway, z)
    } else if let Some(
        railway @ ("rail" | "narrow_gauge" | "tram" | "light_rail" | "funicular" | "subway"
        | "monorail"),
    ) = f.tag("railway")
    {
        (railway, 10)
    } else {
        match f.tag("aeroway") {
            Some("runway") => ("runway", 11),
            Some("taxiway") => ("taxiway", 13),
            _ => return,
        }
    };
    let label = out
        .line(sl::ID)
        .min_zoom(min_zoom)
        .attr(sl::KIND, kind)
        .attr(sl::TUNNEL, is_tunnel(f));
    if let Some(r) = f.tag("ref") {
        let rows: Vec<&str> = r.split(';').map(str::trim).collect();
        let cols = rows
            .iter()
            .map(|row| row.chars().count())
            .max()
            .unwrap_or(0);
        label
            .attr(sl::REF, rows.join("\n"))
            .attr(sl::REF_ROWS, rows.len() as i32)
            .attr(sl::REF_COLS, cols as i32);
    }
    names(f, label, [sl::NAME, sl::NAME_EN, sl::NAME_DE]);
}

pub(crate) fn water_lines(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let (kind, min_zoom, label_zoom) = match f.tag("waterway") {
        Some(k @ ("canal" | "river")) => (k, 9, 12),
        Some(k @ ("stream" | "ditch")) => (k, 14, 14),
        _ => return,
    };
    let (tunnel, bridge) = (is_tunnel(f), is_bridge(f));
    out.line(wl::ID)
        .min_zoom(min_zoom)
        .sort_key(layer_tag(f))
        .attr(wl::KIND, kind)
        .attr(wl::TUNNEL, tunnel)
        .attr(wl::BRIDGE, bridge);
    if f.has("name") {
        let label = out
            .line(wll::ID)
            .min_zoom(label_zoom)
            .attr(wll::KIND, kind)
            .attr(wll::TUNNEL, tunnel)
            .attr(wll::BRIDGE, bridge);
        names(f, label, [wll::NAME, wll::NAME_EN, wll::NAME_DE]);
    }
}

pub(crate) fn dam_pier_lines(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    // Closed ways tagged as areas are handled by the polygon layers.
    if f.closed && f.is("area", "yes") {
        return;
    }
    if f.is("waterway", "dam") && !f.closed {
        out.line(dam_lines::ID)
            .min_zoom(12)
            .attr(dam_lines::KIND, "dam");
    }
    // Closed breakwaters and groynes without `area=yes` are rings (`pier_polygons` skips them).
    if let Some(kind @ ("pier" | "breakwater" | "groyne")) = f.tag("man_made")
        && (!f.closed || kind != "pier")
    {
        out.line(pier_lines::ID)
            .min_zoom(12)
            .attr(pier_lines::KIND, kind);
    }
}

/// Country and state borders: ways that are members of administrative boundary relations.
/// Country borders start at `countries_from`.
pub(crate) fn boundaries(f: &SourceFeature<'_>, out: &mut FeatureCollector, countries_from: u8) {
    let admin_level = f
        .relations
        .iter()
        .filter(|r| r.is("boundary", "administrative"))
        .filter_map(|r| r.tag("admin_level")?.parse::<i32>().ok())
        .chain(
            f.is("boundary", "administrative")
                .then(|| f.tag("admin_level")?.parse::<i32>().ok())
                .flatten(),
        )
        .min();
    let (level, min_zoom) = match admin_level {
        Some(2) => (2, countries_from),
        Some(4) => (4, 7),
        _ => return,
    };
    let maritime = f.is_truthy("maritime") || f.is("natural", "coastline");
    let disputed = f.is("disputed", "yes")
        || f.relations.iter().any(|r| {
            r.is("boundary", "disputed")
                && r.tag("admin_level")
                    .is_none_or(|l| matches!(l, "2" | "3" | "4"))
        });
    out.line(b::ID)
        .min_zoom(min_zoom)
        .sort_key(-level)
        .attr(b::ADMIN_LEVEL, level)
        .attr(b::MARITIME, maritime)
        .attr(b::DISPUTED, disputed);
}

pub(crate) fn aerialways(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let kind = match f.tag("aerialway") {
        Some(
            k @ ("cable_car" | "gondola" | "goods" | "chair_lift" | "drag_lift" | "t-bar" | "j-bar"
            | "platter" | "mixed_lift" | "magic_carpet"),
        ) => k,
        Some("rope_tow") => "rope-tow",
        _ => return,
    };
    let aerialway = out
        .line(aerialways::ID)
        .min_zoom(12)
        .attr(aerialways::KIND, kind);
    names(
        f,
        aerialway,
        [aerialways::NAME, aerialways::NAME_EN, aerialways::NAME_DE],
    );
}

pub(crate) fn ferries(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if !f.is("route", "ferry") {
        return;
    }
    let min_zoom = if f.is("motor_vehicle", "no") { 12 } else { 10 };
    let ferry = out
        .line(ferries::ID)
        .min_zoom(min_zoom)
        .attr(ferries::KIND, "ferry");
    names(
        f,
        ferry,
        [ferries::NAME, ferries::NAME_EN, ferries::NAME_DE],
    );
}
