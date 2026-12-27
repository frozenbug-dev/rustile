//! Interiors (not in Shortbread, optional): rooms, walls, paths, doors and shops inside buildings,
//! from [Simple Indoor Tagging](https://wiki.openstreetmap.org/wiki/Simple_Indoor_Tagging).
//!
//! Every feature is emitted once per floor, with that floor as its numeric `level`: a map then
//! shows one floor with a plain equality filter instead of parsing `0;1` or `0-3` itself.

use rustile_core::{ColId, ElementKind, FeatureCollector, LayerId, SourceFeature};

use crate::{
    area_sort_key, indoor_areas as ia, indoor_buildings as ib, indoor_labels as il,
    indoor_lines as ln, indoor_points as ip, names,
};

/// Most floors one element is repeated on. A source key has 8 bits for the features of an
/// element, which stay unique with up to three features per floor (area, line or label, point).
const MAX_FLOORS: usize = 64;

/// Floors outside of `-LIMIT..=LIMIT` are typing mistakes (or a height, or a year).
const LIMIT: f64 = 200.0;

/// The OSM keys of the places in `indoor_points`, which are also their `kind`.
const PLACES: [&str; 7] = [
    "shop",
    "amenity",
    "office",
    "healthcare",
    "tourism",
    "leisure",
    "craft",
];

/// A layer of the profile whose features are inside of a building, with the columns that the
/// pipeline needs to find out which.
#[derive(Debug, Clone, Copy)]
pub struct InteriorLayer {
    pub layer: LayerId,
    pub level: ColId,
    /// Never set by the profile: see [`building_id`].
    pub building: ColId,
}

/// The layers whose features the pipeline matches to buildings.
pub const INTERIOR_LAYERS: [InteriorLayer; 4] = [
    InteriorLayer {
        layer: ia::ID,
        level: ia::LEVEL,
        building: ia::BUILDING,
    },
    InteriorLayer {
        layer: ln::ID,
        level: ln::LEVEL,
        building: ln::BUILDING,
    },
    InteriorLayer {
        layer: ip::ID,
        level: ip::LEVEL,
        building: ip::BUILDING,
    },
    InteriorLayer {
        layer: il::ID,
        level: il::LEVEL,
        building: il::BUILDING,
    },
];

/// Whether an element is in the `buildings` layer.
#[must_use]
pub fn is_building(f: &SourceFeature<'_>) -> bool {
    f.closed
        && !f.is("area", "no")
        && !f.is("type", "boundary")
        && f.has("building")
        && !f.is("building", "no")
}

/// The number of a building in the `building` columns: twice the id of a way, twice the id of a
/// relation plus one, as in libosmium, because a way and a relation can have the same id.
///
/// A float, exact up to 2^53: `MapLibre` GL JS decodes 64-bit integers of MLT tiles to `BigInt`,
/// which no filter finds equal to a number, and the ids of ways do not fit 32 bits for long.
#[must_use]
pub fn building_id(f: &SourceFeature<'_>) -> f64 {
    (2 * f.id + i64::from(f.kind == ElementKind::Relation)) as f64
}

/// Emits a building that has something in the indoor layers, on the floors `levels` (ascending).
/// `names` are its `name`, `name:en` and `name:de`; `area` is in square Web Mercator metres.
pub fn indoor_building(
    id: f64,
    names: [Option<&str>; 3],
    levels: &[f64],
    area: f64,
    out: &mut FeatureCollector,
) {
    let levels: Vec<String> = levels.iter().map(f64::to_string).collect();
    out.polygon(ib::ID)
        .min_zoom(ib::SCHEMA.min_zoom)
        .sort_key(area_sort_key(area))
        .attr(ib::BUILDING, id)
        .attr_opt(ib::NAME, names[0])
        .attr_opt(ib::NAME_EN, names[1])
        .attr_opt(ib::NAME_DE, names[2])
        .attr(ib::LEVELS, levels.join(";"));
}

/// An element is indoors when it has an `indoor` or `level` tag.
fn is_indoor(f: &SourceFeature<'_>) -> bool {
    !f.is("indoor", "no") && (f.has("indoor") || f.has("level") || f.is("highway", "corridor"))
}

/// The lowest floor of a node or area that [`indoor`] emits as a place in `indoor_points`, or
/// none when it does not: a door with a shop's tags, say, is only a door there.
pub(crate) fn lowest_floor(f: &SourceFeature<'_>) -> Option<f64> {
    let is_place = is_indoor(f) && point_kind(f).is_some_and(|(kind, _)| PLACES.contains(&kind));
    is_place.then(|| floors(f).first().copied()).flatten()
}

/// Emits the indoor layers.
pub(crate) fn indoor(f: &SourceFeature<'_>, is_area: bool, out: &mut FeatureCollector) {
    if !is_indoor(f) {
        return;
    }
    let area = if is_area { area_kind(f) } else { None };
    // A closed way is either a room or a path, never both.
    let line = if area.is_none() && f.kind == ElementKind::Way {
        line_kind(f)
    } else {
        None
    };
    let point = if f.kind == ElementKind::Node || is_area {
        point_kind(f)
    } else {
        None
    };
    if area.is_none() && line.is_none() && point.is_none() {
        return;
    }
    let floors = floors(f);
    let sort_key = match area {
        // The outline of a whole floor lies below its rooms, however large they are.
        Some("level") => i32::MIN,
        Some(_) => area_sort_key(f.area()),
        None => 0,
    };
    for level in floors {
        if let Some(kind) = area {
            out.polygon(ia::ID)
                .min_zoom(ia::SCHEMA.min_zoom)
                .sort_key(sort_key)
                .attr(ia::KIND, kind)
                .attr_opt(ia::ROOM, f.tag("room"))
                .attr_opt(ia::NAME, f.tag("name"))
                .attr_opt(ia::REF, f.tag("ref"))
                .attr(ia::LEVEL, level);
        }
        if let Some(kind) = line {
            out.line(ln::ID)
                .min_zoom(ln::SCHEMA.min_zoom)
                .attr(ln::KIND, kind)
                .attr_opt(ln::CONVEYING, conveying(f))
                .attr(ln::LEVEL, level);
        }
        if let Some((kind, subkind)) = point {
            let feature = out
                .point(ip::ID)
                .min_zoom(ip::SCHEMA.min_zoom)
                .attr(ip::KIND, kind)
                .attr_opt(ip::SUBKIND, subkind)
                .attr_opt(ip::REF, f.tag("ref"))
                .attr(ip::LEVEL, level);
            names(f, feature, [ip::NAME, ip::NAME_EN, ip::NAME_DE]);
        } else if let Some(kind) = area
            // A shop's name is on its point already.
            && (f.has("name") || f.has("ref"))
        {
            let feature = out
                .point(il::ID)
                .min_zoom(il::SCHEMA.min_zoom)
                .sort_key(sort_key)
                .attr(il::KIND, kind)
                .attr_opt(il::ROOM, f.tag("room"))
                .attr_opt(il::REF, f.tag("ref"))
                .attr(il::LEVEL, level);
            names(f, feature, [il::NAME, il::NAME_EN, il::NAME_DE]);
        }
    }
}

fn area_kind(f: &SourceFeature<'_>) -> Option<&'static str> {
    let paved = f.is("area", "yes") || f.kind == ElementKind::Relation;
    match f.tag("indoor") {
        // `shop` is not in Simple Indoor Tagging, but used for the units of malls.
        Some("room" | "shop") => Some("room"),
        Some("area") => Some("area"),
        Some("corridor") => Some("corridor"),
        Some("level") => Some("level"),
        // A closed wall is a ring around something, unless it is drawn with its thickness.
        Some("wall") => paved.then_some("wall"),
        _ if matches!(
            f.tag("highway"),
            Some("corridor" | "footway" | "pedestrian")
        ) =>
        {
            paved.then_some("corridor")
        }
        // The building itself, tagged with the floor of the shop inside.
        _ if f.has("building") => None,
        _ if f.has("room") => Some("room"),
        Some("yes") if f.has("shop") || f.has("amenity") => Some("room"),
        _ => None,
    }
}

fn line_kind(f: &SourceFeature<'_>) -> Option<&'static str> {
    if f.is("indoor", "wall") {
        return Some("wall");
    }
    let moving = conveying(f).is_some();
    match f.tag("highway") {
        Some("steps") if moving => Some("escalator"),
        Some("steps") => Some("steps"),
        Some("footway" | "corridor" | "pedestrian" | "path") if moving => Some("moving_walkway"),
        Some("corridor") => Some("corridor"),
        Some("footway" | "pedestrian" | "path") => Some("footway"),
        None if f.is("indoor", "corridor") => Some("corridor"),
        _ => None,
    }
}

/// The direction an escalator or moving walkway runs in, seen along the line.
fn conveying<'a>(f: &SourceFeature<'a>) -> Option<&'a str> {
    f.tag("conveying").filter(|&v| v != "no")
}

/// The kind of a point and its more specific value, if any.
fn point_kind<'a>(f: &SourceFeature<'a>) -> Option<(&'static str, Option<&'a str>)> {
    let value = |key| f.tag(key).filter(|&v| v != "no");
    // `yes` says no more than the kind.
    let specific = |v| Some(v).filter(|&v| v != "yes");
    if f.is("highway", "elevator") {
        return Some(("elevator", None));
    }
    if f.kind == ElementKind::Node {
        if let Some(v) = value("entrance") {
            return Some(("entrance", specific(v)));
        }
        if f.is("railway", "subway_entrance") {
            return Some(("entrance", Some("subway")));
        }
        if f.is("indoor", "door") || value("door").is_some() {
            return Some(("door", value("door").and_then(specific)));
        }
    }
    PLACES
        .iter()
        .find_map(|&key| value(key).map(|v| (key, specific(v))))
        // Every space of a multi-storey car park.
        .filter(|&(_, v)| v != Some("parking_space"))
}

/// The floors of an element, from `level` and `repeat_on`, ascending: the ground floor when it has
/// neither, none when they cannot be read.
fn floors(f: &SourceFeature<'_>) -> Vec<f64> {
    let mut floors = Vec::new();
    let mut tagged = false;
    for value in [f.tag("level"), f.tag("repeat_on")].into_iter().flatten() {
        tagged = true;
        parse_floors(value, &mut floors);
    }
    if !tagged {
        floors.push(0.0);
    }
    floors.sort_by(f64::total_cmp);
    floors.dedup();
    floors.truncate(MAX_FLOORS);
    floors
}

/// Adds the floors in a list such as `-1;0`, `0-3`, `-2--1` or `0.5`. A range includes both ends
/// and every whole floor between them.
fn parse_floors(value: &str, floors: &mut Vec<f64>) {
    let number = |s: &str| {
        let v: f64 = s.trim().parse().ok()?;
        // Adding 0 turns -0 into 0, which would be another floor to `dedup`'s sort.
        (v.abs() <= LIMIT).then_some(v + 0.0)
    };
    // Commas are not standard, but common enough (also as `0,_1`).
    for part in value.split([';', ',']) {
        let part = part.trim_matches(|c: char| c.is_whitespace() || c == '_');
        if let Some(v) = number(part) {
            floors.push(v);
            continue;
        }
        // The first `-` may be a sign, so any later one can separate the two ends.
        let range = part
            .match_indices('-')
            .filter(|&(i, _)| i > 0)
            .find_map(|(i, _)| Some((number(&part[..i])?, number(&part[i + 1..])?)));
        if let Some((a, b)) = range {
            let (low, high) = (a.min(b), a.max(b));
            floors.extend([low, high]);
            let whole = low.floor() as i32 + 1..high.ceil() as i32;
            floors.extend(whole.map(f64::from));
        }
    }
}
