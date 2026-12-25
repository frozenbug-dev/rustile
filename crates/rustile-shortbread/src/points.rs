//! Point layers. For areas, points are placed on the surface by the pipeline.

use rustile_core::{ColId, FeatureCollector, SourceFeature};

use crate::{
    INDOOR_ZOOM, addresses as a,
    importance::{self, Importance},
    indoor::lowest_floor,
    names, place_labels as pl, pois as p, public_transport as pt, street_labels_points as slp,
    tables, zoom_for_area,
};

/// The first zoom of the largest parks and reserves. The others start once they are about
/// [`PARK_PX`] wide: by z14 the label point of a large one is mostly off the screen.
const PARKS_FROM: u8 = 8;
const PARK_PX: f64 = 64.0;

/// The importance (in percent) of the Wikipedia article about a POI itself.
fn article_importance(f: &SourceFeature<'_>, importance: &Importance) -> Option<i32> {
    let item = f.tag("wikidata")?;
    // The article is often about the company, the state or the town instead of the building.
    let organisation = f.has("office")
        || f.tag("shop")
            .is_some_and(|s| !matches!(s, "mall" | "department_store"))
        || matches!(
            f.tag("amenity"),
            Some("townhall" | "bank" | "post_office" | "embassy" | "fast_food")
        )
        || ["brand:wikidata", "operator:wikidata", "network:wikidata"]
            .iter()
            .any(|key| f.tag(key) == Some(item));
    // A museum in a bank's old head office is still a sight.
    let sight = f.has("historic") || f.has("tourism");
    if organisation && !sight {
        return None;
    }
    importance.get(item)
}

/// Emits a POI; returns whether it did (addresses are not duplicated for POIs).
pub(crate) fn pois(
    f: &SourceFeature<'_>,
    out: &mut FeatureCollector,
    importance: Option<&Importance>,
    indoor: bool,
) -> bool {
    let mut base: Vec<(ColId, &str)> = tables::POI_KEYS
        .iter()
        .filter_map(|&(key, col, values)| {
            f.tag(key).filter(|v| values.contains(v)).map(|v| (col, v))
        })
        .collect();
    if f.closed && !f.has("leisure") && tables::is_reserve(|k| f.tag(k)) {
        base.push((p::LEISURE, "nature_reserve"));
    }
    // Most unnamed gardens are private yards, which would outnumber every other POI.
    let yard = f.is("leisure", "garden") && !f.has("name") && base.len() == 1;
    if base.is_empty() || yard {
        return false;
    }
    let area = if f.closed { f.area() } else { 0.0 };
    let importance = importance
        .and_then(|i| article_importance(f, i))
        .max(importance::of_area(area));
    let mut min_zoom = 14;
    if f.has("name") {
        min_zoom = importance::poi_zoom(importance.unwrap_or(0));
        let park =
            |&(col, v): &(ColId, &str)| col == p::LEISURE && matches!(v, "park" | "nature_reserve");
        if base.iter().any(park) {
            min_zoom = min_zoom.min(zoom_for_area(area, PARK_PX).max(PARKS_FROM));
        }
    }
    let feature = out
        .point(p::ID)
        .min_zoom(min_zoom)
        .sort_key(-importance.unwrap_or(0))
        .attr_opt(p::IMPORTANCE, importance);
    if indoor {
        feature.attr_opt_from(p::LEVEL, lowest_floor(f), INDOOR_ZOOM);
    }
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

pub(crate) fn place_labels(
    f: &SourceFeature<'_>,
    out: &mut FeatureCollector,
    importance: Option<&Importance>,
) {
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
    let importance = importance.and_then(|i| i.get(f.tag("wikidata")?));
    // A small famous place goes before larger ones nobody has heard of.
    let rank = importance
        .and_then(importance::as_population)
        .map_or(population, |p| p.max(population));
    let label = out
        .point(pl::ID)
        .min_zoom(min_zoom)
        .sort_key(-(rank.min(8_000_000) as i32))
        .attr(pl::KIND, kind)
        .attr(pl::POPULATION, population)
        .attr_opt(pl::IMPORTANCE, importance);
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
