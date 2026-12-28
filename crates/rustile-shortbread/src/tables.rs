//! Tag tables from the Shortbread v1.0 specification.

use rustile_core::{ColId, SourceFeature};

use crate::pois;

/// `(min zoom, rank within z-order)` for each `streets` kind taken from `highway`.
pub(crate) fn highway_zoom_rank(kind: &str) -> Option<(u8, i32)> {
    Some(match kind {
        "motorway" => (4, 30),
        "trunk" => (5, 29),
        "primary" => (6, 28),
        "secondary" => (7, 27),
        "tertiary" => (8, 26),
        "unclassified" | "residential" => (11, 20),
        "busway" | "bus_guideway" => (12, 19),
        "living_street" => (12, 18),
        "pedestrian" => (13, 18),
        "service" => (13, 17),
        "track" => (13, 12),
        "footway" | "steps" | "path" | "cycleway" => (13, 10),
        _ => return None,
    })
}

/// Min zoom of `street_labels` by `highway` value (links keep their `_link` kind here).
pub(crate) fn street_label_zoom(highway: &str) -> Option<u8> {
    Some(match highway {
        "motorway" => 10,
        "trunk" | "primary" => 12,
        "motorway_link" | "trunk_link" | "primary_link" | "secondary" | "secondary_link"
        | "tertiary" => 13,
        "tertiary_link" | "unclassified" | "residential" | "living_street" | "busway"
        | "bus_guideway" | "service" | "pedestrian" | "track" | "footway" | "steps" | "path"
        | "cycleway" => 14,
        _ => return None,
    })
}

/// `land` kind and min zoom.
pub(crate) fn land_kind<'a>(f: &SourceFeature<'a>) -> Option<(&'a str, u8)> {
    if let Some(v) = f.tag("landuse") {
        let z = match v {
            "forest" => 7,
            "residential" => 8,
            "industrial" | "commercial" | "garages" | "retail" | "railway" | "landfill"
            | "brownfield" | "greenfield" | "farmyard" | "farmland" => 10,
            "quarry"
            | "grass"
            | "meadow"
            | "orchard"
            | "vineyard"
            | "allotments"
            | "village_green"
            | "recreation_ground"
            | "greenhouse_horticulture"
            | "plant_nursery" => 11,
            "cemetery" => 13,
            _ => 0,
        };
        if z > 0 {
            return Some((v, z));
        }
    }
    if let Some(v) = f.tag("natural") {
        match v {
            "wood" => return Some(("forest", 7)),
            "sand" | "beach" => return Some((v, 10)),
            "heath" | "scrub" | "grassland" | "bare_rock" | "scree" | "shingle" => {
                return Some((v, 11));
            }
            _ => {}
        }
    }
    if let Some(v @ ("swamp" | "bog" | "string_bog" | "wet_meadow" | "marsh")) = f.tag("wetland") {
        return Some((v, 11));
    }
    if let Some(v @ ("golf_course" | "park" | "garden" | "playground" | "miniature_golf")) =
        f.tag("leisure")
    {
        return Some((v, 11));
    }
    if f.is("amenity", "grave_yard") {
        return Some(("grave_yard", 13));
    }
    None
}

/// Default `population` of capitals, by `place`.
pub(crate) fn default_population(place: &str) -> i64 {
    match place {
        "city" => 100_000,
        "town" => 5_000,
        "village" => 100,
        _ => 50,
    }
}

/// Whether an area is a nature reserve or national park, from a lookup of its tags. Many are only
/// tagged as protected areas; of those, the classes 1 to 5 of the IUCN are nature, and the others
/// mostly water protection, treaties and EU habitat sites that overlap the actual parks.
pub(crate) fn is_reserve<'a>(tag: impl Fn(&str) -> Option<&'a str>) -> bool {
    tag("name").is_some()
        && (tag("leisure") == Some("nature_reserve")
            || match tag("boundary") {
                Some("national_park") => true,
                Some("protected_area") => matches!(
                    tag("protect_class"),
                    Some("1" | "1a" | "1b" | "2" | "3" | "4" | "5")
                ),
                _ => false,
            })
}

/// POI keys, their attribute column and the values that make an element a POI. Shortbread has no
/// parks, gardens, nature reserves, museums, galleries, aquariums or attractions, and lists
/// playgrounds and dog parks only under `amenity`, where OSM no longer maps them.
pub(crate) const POI_KEYS: &[(&str, ColId, &[&str])] = &[
    (
        "amenity",
        pois::AMENITY,
        &[
            "arts_centre",
            "atm",
            "bank",
            "bar",
            "bench",
            "bicycle_rental",
            "biergarten",
            "cafe",
            "car_rental",
            "car_sharing",
            "car_wash",
            "cinema",
            "clinic",
            "college",
            "community_centre",
            "courthouse",
            "dentist",
            "doctors",
            "dog_park",
            "drinking_water",
            "embassy",
            "fast_food",
            "fire_station",
            "food_court",
            "fountain",
            "grave_yard",
            "hospital",
            "hunting_stand",
            "library",
            "marketplace",
            "nightclub",
            "nursing_home",
            "pharmacy",
            "place_of_worship",
            "playground",
            "police",
            "post_box",
            "post_office",
            "prison",
            "pub",
            "public_building",
            "recycling",
            "restaurant",
            "school",
            "shelter",
            "telephone",
            "theatre",
            "toilets",
            "townhall",
            "university",
            "vending_machine",
            "veterinary",
            "waste_basket",
        ],
    ),
    (
        "emergency",
        pois::EMERGENCY,
        &["defibrillator", "fire_hydrant", "phone"],
    ),
    ("highway", pois::HIGHWAY, &["emergency_access_point"]),
    (
        "historic",
        pois::HISTORIC,
        &[
            "archaeological_site",
            "battlefield",
            "castle",
            "fort",
            "memorial",
            "monument",
            "ruins",
            "wayside_cross",
            "wayside_shrine",
        ],
    ),
    (
        "leisure",
        pois::LEISURE,
        &[
            "dog_park",
            "garden",
            "golf_course",
            "ice_rink",
            "nature_reserve",
            "park",
            "pitch",
            "playground",
            "sports_centre",
            "stadium",
            "swimming_pool",
            "water_park",
        ],
    ),
    (
        "man_made",
        pois::MAN_MADE,
        &[
            "lighthouse",
            "surveillance",
            "tower",
            "wastewater_plant",
            "water_well",
            "water_works",
            "watermill",
            "windmill",
        ],
    ),
    ("office", pois::OFFICE, &["diplomatic"]),
    (
        "shop",
        pois::SHOP,
        &[
            "alcohol",
            "bakery",
            "beauty",
            "beverages",
            "bicycle",
            "books",
            "butcher",
            "car",
            "chemist",
            "clothes",
            "computer",
            "convenience",
            "department_store",
            "doityourself",
            "dry_cleaning",
            "florist",
            "furniture",
            "garden_centre",
            "general",
            "gift",
            "greengrocer",
            "hairdresser",
            "hardware",
            "jewelry",
            "kiosk",
            "laundry",
            "mall",
            "mobile_phone",
            "newsagent",
            "optician",
            "outdoor",
            "shoes",
            "sports",
            "stationery",
            "supermarket",
            "toys",
            "travel_agency",
            "video",
        ],
    ),
    (
        "tourism",
        pois::TOURISM,
        &[
            "artwork",
            "alpine_hut",
            "aquarium",
            "attraction",
            "bed_and_breakfast",
            "camp_site",
            "caravan_site",
            "chalet",
            "gallery",
            "guest_house",
            "hostel",
            "hotel",
            "information",
            "motel",
            "museum",
            "picnic_site",
            "theme_park",
            "viewpoint",
            "zoo",
        ],
    ),
];
