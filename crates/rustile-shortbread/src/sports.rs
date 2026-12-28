//! Ski pistes and golf courses in detail (not in Shortbread), from
//! [`piste:type`](https://wiki.openstreetmap.org/wiki/Pistes) and
//! [`golf`](https://wiki.openstreetmap.org/wiki/Key:golf).

use rustile_core::{ElementKind, FeatureCollector, SourceFeature};

use crate::{
    area_sort_key, golf_areas as ga, golf_holes as gh, golf_labels as gl, golf_pins as gp,
    piste_areas as pa, piste_lines as pl,
};

const KINDS: [&str; 10] = [
    "downhill",
    "nordic",
    "skitour",
    "hike",
    "sled",
    "sleigh",
    "ice_skate",
    "snow_park",
    "playground",
    "connection",
];

const DIFFICULTIES: [&str; 7] = [
    "novice",
    "easy",
    "intermediate",
    "advanced",
    "expert",
    "freeride",
    "extreme",
];

/// Emits `piste_areas` or `piste_lines`: mappers draw a piste as an area, a line down its middle,
/// or both. A line runs in the direction of the way, which is downhill.
pub(crate) fn pistes(f: &SourceFeature<'_>, is_area: bool, out: &mut FeatureCollector) {
    let own = f.tag("piste:type").and_then(piste_kind);
    // The routes this way is a part of. Lifts can be members too.
    let is_lift = f.has("aerialway");
    let route = f
        .relations
        .iter()
        .filter(|r| !is_lift && is_piste_route(|k| r.tag(k)))
        .filter_map(|r| Some((r, piste_kind(r.tag("piste:type")?)?)))
        .find(|&(_, kind)| own.is_none_or(|own| own == kind));
    let Some(kind) = own.or(route.map(|(_, kind)| kind)) else {
        return;
    };
    let difficulty = |value| known(value, &DIFFICULTIES);
    let own_difficulty = f.tag("piste:difficulty").and_then(difficulty);
    if own.is_some() && is_area && is_piste_area(f, kind) {
        out.polygon(pa::ID)
            .min_zoom(12)
            .sort_key(area_sort_key(f.area()))
            .attr(pa::KIND, kind)
            .attr_opt(pa::DIFFICULTY, own_difficulty);
        return;
    }
    if f.kind != ElementKind::Way {
        return;
    }
    let from_route = |key: &str| route.and_then(|(relation, _)| relation.tag(key));
    // On a piste along a road, the plain tags are those of the road.
    let of_piste = |key| f.tag(key).filter(|_| !f.has("highway"));
    let name = f
        .tag("piste:name")
        .or_else(|| of_piste("name"))
        .or_else(|| from_route("piste:name"))
        .or_else(|| from_route("name"));
    let reference = f
        .tag("piste:ref")
        .or_else(|| of_piste("ref"))
        .or_else(|| from_route("piste:ref"))
        .or_else(|| from_route("ref"));
    out.line(pl::ID)
        .min_zoom(12)
        .attr(pl::KIND, kind)
        .attr_opt(
            pl::DIFFICULTY,
            own_difficulty.or_else(|| from_route("piste:difficulty").and_then(difficulty)),
        )
        .attr_opt(pl::NAME, name)
        .attr_opt(pl::REF, reference);
}

/// Whether a relation is one piste made of several ways. Not `type=site`, which is a whole resort.
pub(crate) fn is_piste_route<'a>(tag: impl Fn(&str) -> Option<&'a str>) -> bool {
    tag("type") == Some("route") && tag("piste:type").and_then(piste_kind).is_some()
}

/// Closed ways are loops unless tagged `area=yes`, except where a loop makes no sense: nothing
/// runs downhill in a circle.
fn is_piste_area(f: &SourceFeature<'_>, kind: &str) -> bool {
    f.kind == ElementKind::Relation
        || f.is("area", "yes")
        || matches!(kind, "downhill" | "snow_park" | "playground" | "ice_skate")
}

fn piste_kind(value: &str) -> Option<&'static str> {
    known(value, &KINDS)
}

/// The first known value of a list: `nordic;hike` is a nordic piste that people also walk on.
fn known(value: &str, known: &[&'static str]) -> Option<&'static str> {
    value
        .split(';')
        .find_map(|v| known.iter().copied().find(|&k| k == v.trim()))
}

/// Emits `golf_areas`, `golf_holes`, `golf_labels` and `golf_pins`.
pub(crate) fn golf(f: &SourceFeature<'_>, is_area: bool, out: &mut FeatureCollector) {
    let Some(value) = f.tag("golf") else {
        return;
    };
    if is_area {
        // In drawing order: a green lies on the fairway, and a bunker can lie in either.
        let (kind, rank) = match value {
            "rough" => ("rough", 0),
            "driving_range" => ("driving_range", 1),
            "fairway" => ("fairway", 2),
            "tee" => ("tee", 3),
            "green" => ("green", 4),
            "water_hazard" | "lateral_water_hazard" => ("water_hazard", 5),
            "bunker" => ("bunker", 6),
            _ => return,
        };
        out.polygon(ga::ID)
            .min_zoom(14)
            .sort_key(rank)
            .attr(ga::KIND, kind);
    } else if value == "hole" && f.kind == ElementKind::Way {
        let par = f.tag("par").and_then(|v| v.parse::<i32>().ok());
        out.line(gh::ID)
            .min_zoom(14)
            .attr_opt(gh::REF, f.tag("ref"))
            .attr_opt(gh::NAME, f.tag("name"))
            .attr_opt(gh::PAR, par);
        // A line has a middle in every tile it crosses, and would be numbered in each.
        if f.has("ref") || f.has("name") {
            out.point(gl::ID)
                .min_zoom(14)
                .attr_opt(gl::REF, f.tag("ref"))
                .attr_opt(gl::NAME, f.tag("name"))
                .attr_opt(gl::PAR, par);
        }
    } else if value == "pin" && f.kind == ElementKind::Node {
        out.point(gp::ID)
            .min_zoom(14)
            .attr_opt(gp::REF, f.tag("ref"));
    }
}
