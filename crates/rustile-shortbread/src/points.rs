//! Point layers. For areas, points are placed on the surface by the pipeline.

use rustile_core::{ColId, FeatureCollector, SourceFeature};

use crate::{
    addresses as a, names, place_labels as pl, pois as p, public_transport as pt,
    street_labels_points as slp, tables,
};

/// Emits a POI; returns whether it did (addresses are not duplicated for POIs).
pub(crate) fn pois(f: &SourceFeature<'_>, out: &mut FeatureCollector) -> bool {
    let base: Vec<(ColId, &str)> = tables::POI_KEYS
        .iter()
        .filter_map(|&(key, col, values)| {
            f.tag(key).filter(|v| values.contains(v)).map(|v| (col, v))
        })
        .collect();
    // Most unnamed gardens are private yards, which would outnumber every other POI.
    let yard = f.is("leisure", "garden") && !f.has("name") && base.len() == 1;
    if base.is_empty() || yard {
        return false;
    }
    let feature = out.point(p::ID).min_zoom(14);
    for (col, value) in base {
        feature.attr(col, value);
    }
    names(f, feature, [p::NAME, p::NAME_EN, p::NAME_DE]);
    feature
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
    true
}

pub(crate) fn public_transport(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let (kind, min_zoom) = match (
        f.tag("aeroway"),
        f.tag("railway"),
        f.tag("amenity"),
        f.tag("highway"),
        f.tag("aerialway"),
    ) {
        (Some("aerodrome"), ..) => ("aerodrome", 11),
        (Some("helipad"), ..) => ("helipad", 13),
        (_, Some(k @ ("station" | "halt")), ..) => (k, 13),
        (_, Some("tram_stop"), ..) => ("tram_stop", 14),
        (_, _, Some("bus_station"), ..) => ("bus_station", 13),
        (_, _, Some("ferry_terminal"), ..) => ("ferry_terminal", 12),
        (_, _, _, Some("bus_stop"), _) => ("bus_stop", 14),
        (.., Some("station")) => ("aerialway_station", 13),
        _ => return,
    };
    let feature = out
        .point(pt::ID)
        .min_zoom(min_zoom)
        .attr(pt::KIND, kind)
        .attr_opt(pt::IATA, f.tag("iata"));
    names(f, feature, [pt::NAME, pt::NAME_EN, pt::NAME_DE]);
}

pub(crate) fn place_labels(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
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
    let label = out
        .point(pl::ID)
        .min_zoom(min_zoom)
        .sort_key(-(population.min(8_000_000) as i32))
        .attr(pl::KIND, kind)
        .attr(pl::POPULATION, population);
    names(f, label, [pl::NAME, pl::NAME_EN, pl::NAME_DE]);
}

pub(crate) fn street_labels_points(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    if !f.is("highway", "motorway_junction") {
        return;
    }
    let label = out
        .point(slp::ID)
        .min_zoom(12)
        .attr(slp::KIND, "motorway_junction")
        .attr_opt(slp::REF, f.tag("ref"));
    names(f, label, [slp::NAME, slp::NAME_EN, slp::NAME_DE]);
}

pub(crate) fn addresses(f: &SourceFeature<'_>, out: &mut FeatureCollector) {
    let (name, number) = (f.tag("addr:housename"), f.tag("addr:housenumber"));
    if name.is_none() && number.is_none() {
        return;
    }
    out.point(a::ID)
        .min_zoom(14)
        .attr_opt(a::HOUSENAME, name)
        .attr_opt(a::HOUSENUMBER, number);
}
