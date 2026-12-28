use rustile_core::{
    ElementKind, EmittedFeature, FeatureCollector, GeomKind, Profile, RelationRef, SourceFeature,
    SourceGeometry, Value,
};

use crate::*;

struct Area(f64);

impl SourceGeometry for Area {
    fn area(&self) -> f64 {
        self.0
    }
    fn length(&self) -> f64 {
        0.0
    }
}

fn run_feature(f: &SourceFeature<'_>) -> Vec<EmittedFeature> {
    let mut out = FeatureCollector::new(14);
    Shortbread::default().process(f, &mut out);
    out.drain().collect()
}

fn run(kind: ElementKind, closed: bool, tags: &[(&str, &str)]) -> Vec<EmittedFeature> {
    run_feature(&SourceFeature::new(kind, 1, tags, closed))
}

fn attrs(f: &EmittedFeature, z: u8) -> Vec<(ColId, Value)> {
    f.attrs_at(z).collect()
}

#[test]
fn layer_ids_match_schema_order() {
    assert_eq!(LAYERS.len(), 41);
    for l in INTERIOR_LAYERS {
        let columns = LAYERS[usize::from(l.layer.0)].columns;
        assert_eq!(columns[usize::from(l.level.0)].name, "level");
        assert_eq!(columns[usize::from(l.building.0)].name, "building");
    }
    // The indoor layers are only declared when asked for.
    assert_eq!(Shortbread::default().layers().len(), 36);
    assert_eq!(LAYERS[usize::from(indoor_areas::ID.0)].name, "indoor_areas");
    assert_eq!(
        LAYERS[usize::from(indoor_labels::ID.0)].name,
        "indoor_labels"
    );
    assert_eq!(LAYERS[usize::from(timezones::ID.0)].name, "timezones");
    assert_eq!(LAYERS[usize::from(piste_areas::ID.0)].name, "piste_areas");
    assert_eq!(LAYERS[usize::from(golf_labels::ID.0)].name, "golf_labels");
    assert_eq!(LAYERS[usize::from(land_cover::ID.0)].name, "land_cover");
    assert_eq!(LAYERS[usize::from(bathymetry::ID.0)].name, "bathymetry");
    assert_eq!(LAYERS[usize::from(ocean::ID.0)].name, "ocean");
    assert_eq!(LAYERS[usize::from(addresses::ID.0)].name, "addresses");
    assert_eq!(LAYERS[usize::from(place_labels::ID.0)].name, "place_labels");
    assert_eq!(pois::SCHEMA.columns[usize::from(pois::ATM.0)].name, "atm");
    let mut names: Vec<_> = LAYERS.iter().map(|l| l.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), LAYERS.len(), "layer names are unique");
}

#[test]
fn road_and_residential_minimum_zooms() {
    for (kind, zoom) in [
        ("motorway", 4),
        ("trunk", 5),
        ("primary", 6),
        ("secondary", 7),
        ("tertiary", 8),
        ("unclassified", 11),
        ("residential", 11),
        ("living_street", 12),
        ("pedestrian", 13),
        ("service", 13),
    ] {
        let fs = run(ElementKind::Way, false, &[("highway", kind)]);
        let road = fs.iter().find(|f| f.layer == streets::ID).unwrap();
        assert_eq!(road.min_zoom, zoom, "{kind}");
    }
    for (kind, zoom) in [("residential", 8), ("industrial", 10), ("farmland", 10)] {
        let fs = run(ElementKind::Way, true, &[("landuse", kind)]);
        let area = fs.iter().find(|f| f.layer == land::ID).unwrap();
        assert_eq!(area.min_zoom, zoom, "{kind}");
    }
}

#[test]
fn construction_is_distinct_from_open_and_proposed_roads() {
    for (future, zoom) in [
        (Some("motorway_link"), 9),
        (Some("primary"), 9),
        (Some("secondary"), 12),
        (Some("residential"), 13),
        (None, 13),
    ] {
        let mut tags = vec![("highway", "construction")];
        if let Some(kind) = future {
            tags.push(("construction", kind));
        }
        let fs = run(ElementKind::Way, false, &tags);
        let road = &fs[0];
        assert_eq!((road.layer, road.min_zoom), (streets::ID, zoom));
        let attributes = attrs(road, zoom);
        assert!(attributes.contains(&(streets::KIND, Value::from("construction"))));
        assert_eq!(
            attributes
                .into_iter()
                .find(|(col, _)| *col == streets::CONSTRUCTION)
                .map(|(_, v)| v),
            future.map(Value::from)
        );
        assert!(
            attrs(road, 14)
                .contains(&(streets::LINK, Value::Bool(future == Some("motorway_link"))))
        );
    }
    for tags in [
        [("highway", "proposed"), ("proposed", "primary")],
        [("highway", "construction"), ("area", "yes")],
    ] {
        assert!(
            run(ElementKind::Way, true, &tags)
                .iter()
                .all(|f| f.layer != streets::ID)
        );
    }
    let open = run(
        ElementKind::Way,
        false,
        &[("highway", "primary"), ("construction", "minor")],
    );
    assert!(attrs(&open[0], 14).contains(&(streets::KIND, Value::from("primary"))));
    assert!(
        !attrs(&open[0], 14)
            .iter()
            .any(|(col, _)| *col == streets::CONSTRUCTION)
    );
}

#[test]
fn motorway_link_is_street_with_link() {
    let fs = run(
        ElementKind::Way,
        false,
        &[("highway", "motorway_link"), ("bridge", "yes")],
    );
    assert_eq!(fs.len(), 1);
    assert_eq!((fs[0].layer, fs[0].min_zoom), (streets::ID, 4));
    let a = attrs(&fs[0], 11);
    assert!(a.contains(&(streets::KIND, Value::from("motorway"))));
    assert!(a.contains(&(streets::LINK, Value::Bool(true))));
    assert!(!attrs(&fs[0], 10).iter().any(|(c, _)| *c == streets::LINK));
}

#[test]
fn named_street_gets_label_with_ref_rows() {
    let fs = run(
        ElementKind::Way,
        false,
        &[
            ("highway", "primary"),
            ("name", "Bd. Unirii"),
            ("ref", "DN1;E60"),
        ],
    );
    let label = fs.iter().find(|f| f.layer == street_labels::ID).unwrap();
    assert_eq!(label.min_zoom, 12);
    let a = attrs(label, 14);
    assert!(a.contains(&(street_labels::REF, Value::from("DN1\nE60"))));
    assert!(a.contains(&(street_labels::REF_ROWS, Value::I32(2))));
    assert!(a.contains(&(street_labels::REF_COLS, Value::I32(3))));
}

#[test]
fn closed_building_way_and_relation_are_polygons() {
    for kind in [ElementKind::Way, ElementKind::Relation] {
        let fs = run(kind, true, &[("building", "yes")]);
        assert_eq!(fs.len(), 1, "{kind:?}");
        assert_eq!(attrs(&fs[0], 14), [(buildings::DUMMY, Value::I32(1))]);
        assert_eq!(
            (fs[0].layer, fs[0].kind),
            (buildings::ID, GeomKind::Polygon)
        );
    }
    assert!(run(ElementKind::Way, false, &[("building", "yes")]).is_empty());
}

#[test]
fn building_dimensions_are_optional_and_heights_are_metres() {
    let tags = [
        ("building", "apartments"),
        ("height", " 18.5 m "),
        ("min_height", "3"),
        ("building:levels", "5"),
        ("building:min_level", "1"),
        ("roof:height", "2.5m"),
        ("roof:shape", "gabled"),
    ];
    for kind in [ElementKind::Way, ElementKind::Relation] {
        let fs = run(kind, true, &tags);
        assert_eq!(fs[0].min_zoom, 14);
        assert_eq!(
            attrs(&fs[0], 14),
            [
                (buildings::DUMMY, Value::I32(1)),
                (buildings::HEIGHT, Value::F64(18.5)),
                (buildings::MIN_HEIGHT, Value::F64(3.0)),
                (buildings::LEVELS, Value::F64(5.0)),
                (buildings::MIN_LEVEL, Value::F64(1.0)),
                (buildings::ROOF_HEIGHT, Value::F64(2.5)),
                (buildings::ROOF_SHAPE, Value::from("gabled")),
            ]
        );
    }
    for (tag, expected) in [("10 ft", 3.048), ("10' 6\"", 3.2004), ("10'", 3.048)] {
        let fs = run(
            ElementKind::Way,
            true,
            &[("building", "yes"), ("height", tag)],
        );
        assert!(
            attrs(&fs[0], 14)
                .iter()
                .any(|(col, value)| *col == buildings::HEIGHT
                    && matches!(value, Value::F64(m) if (m - expected).abs() < 1e-10))
        );
    }
}

#[test]
fn invalid_measurements_do_not_invent_a_height_or_hide_valid_levels() {
    for value in ["NaN", "inf", "-1", "3;4", "12 mm", "5'13\"", "unknown"] {
        let fs = run(
            ElementKind::Way,
            true,
            &[
                ("building", "yes"),
                ("height", value),
                ("building:levels", "2.5"),
                ("building:min_level", "0"),
                ("roof:height", "NaN"),
                ("roof:shape", "  "),
            ],
        );
        assert_eq!(
            attrs(&fs[0], 14),
            [
                (buildings::DUMMY, Value::I32(1)),
                (buildings::LEVELS, Value::F64(2.5)),
                (buildings::MIN_LEVEL, Value::F64(0.0)),
            ]
        );
    }
}

#[test]
fn pois_come_from_nodes_and_areas_without_duplicate_addresses() {
    let tags = [
        ("amenity", "cafe"),
        ("cuisine", "coffee"),
        ("addr:housenumber", "3"),
    ];
    let fs = run(ElementKind::Node, false, &tags);
    assert_eq!(fs.len(), 1);
    assert!(attrs(&fs[0], 14).contains(&(pois::CUISINE, Value::from("coffee"))));

    let fs = run(
        ElementKind::Way,
        true,
        &[("amenity", "school"), ("name", "Liceu")],
    );
    let layers: Vec<_> = fs.iter().map(|f| (f.layer, f.kind)).collect();
    assert!(layers.contains(&(sites::ID, GeomKind::Polygon)));
    assert!(layers.contains(&(pois::ID, GeomKind::Point)));

    let fs = run(ElementKind::Node, false, &[("addr:housenumber", "12")]);
    assert_eq!(fs[0].layer, addresses::ID);
}

#[test]
fn parks_and_sights_are_pois() {
    for (key, value) in [
        ("leisure", "park"),
        ("leisure", "nature_reserve"),
        ("leisure", "playground"),
        ("leisure", "dog_park"),
        ("tourism", "museum"),
        ("tourism", "gallery"),
        ("tourism", "aquarium"),
        ("tourism", "attraction"),
    ] {
        let fs = run(ElementKind::Way, true, &[(key, value), ("name", "Central")]);
        let poi = fs.iter().find(|f| f.layer == pois::ID).expect(value);
        assert_eq!(poi.kind, GeomKind::Point);
        assert!(attrs(poi, 14).contains(&(pois::NAME, Value::from("Central"))));
    }
}

#[test]
fn unnamed_gardens_are_not_pois() {
    let is_poi = |tags: &[(&str, &str)]| {
        run(ElementKind::Way, true, tags)
            .iter()
            .any(|f| f.layer == pois::ID)
    };
    assert!(is_poi(&[("leisure", "garden"), ("name", "Botanica")]));
    assert!(is_poi(&[("leisure", "garden"), ("tourism", "attraction")]));
    assert!(!is_poi(&[("leisure", "garden")]));
}

#[test]
fn named_lake_gets_area_and_label() {
    let tags = [("natural", "water"), ("name", "Lacul Snagov")];
    let f = SourceFeature {
        geometry: &Area(5_750_000.0),
        ..SourceFeature::new(ElementKind::Relation, 1, &tags, true)
    };
    let fs = run_feature(&f);
    let water = fs.iter().find(|f| f.layer == water_polygons::ID).unwrap();
    assert!(attrs(water, 14).contains(&(water_polygons::WAY_AREA, Value::F64(5_750_000.0))));
    let label = fs
        .iter()
        .find(|f| f.layer == water_polygons_labels::ID)
        .unwrap();
    assert_eq!(label.kind, GeomKind::Point);
    assert!(label.min_zoom >= 4);
}

#[test]
fn boundary_ways_take_admin_level_from_relations() {
    let state = [
        ("type".into(), "boundary".into()),
        ("boundary".into(), "administrative".into()),
        ("admin_level".into(), "4".into()),
    ];
    let country = [
        ("type".into(), "boundary".into()),
        ("boundary".into(), "administrative".into()),
        ("admin_level".into(), "2".into()),
    ];
    let relations = [
        RelationRef {
            id: 1,
            role: "outer",
            tags: &state,
        },
        RelationRef {
            id: 2,
            role: "outer",
            tags: &country,
        },
    ];
    let f = SourceFeature {
        relations: &relations,
        ..SourceFeature::new(ElementKind::Way, 1, &[("maritime", "yes")], false)
    };
    let fs = run_feature(&f);
    assert_eq!(fs.len(), 1);
    assert_eq!((fs[0].layer, fs[0].min_zoom), (boundaries::ID, 0));
    let a = attrs(&fs[0], 0);
    assert!(a.contains(&(boundaries::ADMIN_LEVEL, Value::I32(2))));
    assert!(a.contains(&(boundaries::MARITIME, Value::Bool(true))));
}

#[test]
fn country_relation_gets_boundary_label() {
    let tags = [
        ("type", "boundary"),
        ("boundary", "administrative"),
        ("admin_level", "2"),
        ("name", "România"),
    ];
    let f = SourceFeature {
        geometry: &Area(238_397e6),
        ..SourceFeature::new(ElementKind::Relation, 1, &tags, true)
    };
    let fs = run_feature(&f);
    assert_eq!(fs.len(), 1);
    assert_eq!((fs[0].layer, fs[0].min_zoom), (boundary_labels::ID, 4));
    assert!(attrs(&fs[0], 4).contains(&(boundary_labels::WAY_AREA, Value::F64(238_397e2))));
}

#[test]
fn keeps_only_relevant_relations() {
    assert!(Shortbread::default().keep_relation(&[("type", "multipolygon")]));
    assert!(
        Shortbread::default()
            .keep_relation(&[("type", "boundary"), ("boundary", "administrative")])
    );
    assert!(
        !Shortbread::default().keep_relation(&[("type", "boundary"), ("boundary", "postal_code")])
    );
    assert!(!Shortbread::default().keep_relation(&[("type", "route")]));
}

fn run_source(source: &'static str, tags: &[(&str, &str)]) -> Vec<EmittedFeature> {
    let f = SourceFeature {
        source,
        ..SourceFeature::new(ElementKind::Shape, 1, tags, true)
    };
    run_feature(&f)
}

#[test]
fn natural_earth_physical_labels() {
    let fs = run_source(
        "ne_10m_geography_marine_polys",
        &[
            ("featurecla", "sea"),
            ("name", "Black Sea"),
            ("name_en", "Black Sea"),
            ("name_de", "Schwarzes Meer"),
            ("min_label", "3.5"),
            ("max_label", "8.0"),
            ("scalerank", "1"),
        ],
    );
    assert_eq!(fs.len(), 1);
    let f = &fs[0];
    assert_eq!(
        (f.layer, f.kind, f.min_zoom, f.max_zoom),
        (physical_labels::ID, GeomKind::Point, 3, 8)
    );
    let a = attrs(f, 5);
    assert!(a.contains(&(physical_labels::KIND, Value::from("sea"))));
    assert!(a.contains(&(physical_labels::NAME_DE, Value::from("Schwarzes Meer"))));
    assert!(a.contains(&(physical_labels::RANK, Value::from(1i64))));
    // Upper-case `name` gives way to `name_en`; unknown classes are dropped.
    let fs = run_source(
        "ne_10m_geography_regions_polys",
        &[
            ("featurecla", "Continent"),
            ("name", "AFRICA"),
            ("name_en", "Africa"),
        ],
    );
    assert!(attrs(&fs[0], 0).contains(&(physical_labels::NAME, Value::from("Africa"))));
    let fs = run_source(
        "ne_10m_geography_regions_polys",
        &[("featurecla", "Dragons-be-here"), ("name", "x")],
    );
    assert!(fs.is_empty());
}

#[test]
fn natural_earth_bathymetry() {
    let fs = run_source(
        "ne_10m_bathymetry_G_4000",
        &[("featurecla", "Bathymetry"), ("depth", "4000")],
    );
    assert_eq!(fs.len(), 1);
    let f = &fs[0];
    assert_eq!(
        (f.layer, f.min_zoom, f.max_zoom),
        (bathymetry::ID, 0, natural_earth::BATHYMETRY_MAX_ZOOM)
    );
    assert_eq!(f.sort_key, 4000);
    assert!(attrs(f, 0).contains(&(bathymetry::DEPTH, Value::from(4000i64))));
}

fn layers_of(fs: &[EmittedFeature]) -> Vec<LayerId> {
    fs.iter().map(|f| f.layer).collect()
}

#[test]
fn street_polygons_need_area_yes_on_ways_but_not_relations() {
    let service = [("highway", "service")];
    // A closed service way without `area=yes` is a loop road.
    assert!(!layers_of(&run(ElementKind::Way, true, &service)).contains(&street_polygons::ID));
    let area = [("highway", "service"), ("area", "yes")];
    assert!(layers_of(&run(ElementKind::Way, true, &area)).contains(&street_polygons::ID));
    let relation = [
        ("type", "multipolygon"),
        ("highway", "pedestrian"),
        ("name", "Piața Mare"),
    ];
    let layers = layers_of(&run(ElementKind::Relation, true, &relation));
    assert!(layers.contains(&street_polygons::ID));
    assert!(layers.contains(&streets_polygons_labels::ID));
}

#[test]
fn closed_breakwaters_are_lines_unless_areas() {
    let ring = [("man_made", "breakwater")];
    assert_eq!(
        layers_of(&run(ElementKind::Way, true, &ring)),
        [pier_lines::ID]
    );
    let area = [("man_made", "breakwater"), ("area", "yes")];
    assert_eq!(
        layers_of(&run(ElementKind::Way, true, &area)),
        [pier_polygons::ID]
    );
    // A closed pier is an area.
    let pier = [("man_made", "pier")];
    assert_eq!(
        layers_of(&run(ElementKind::Way, true, &pier)),
        [pier_polygons::ID]
    );
    assert_eq!(
        layers_of(&run(ElementKind::Way, false, &pier)),
        [pier_lines::ID]
    );
}

#[test]
fn timezone_polygons_at_every_zoom() {
    let fs = run_source(TIMEZONES, &[("tzid", "Europe/Bucharest")]);
    assert_eq!(fs.len(), 1);
    assert_eq!(
        (fs[0].layer, fs[0].kind, fs[0].min_zoom, fs[0].max_zoom),
        (timezones::ID, GeomKind::Polygon, 0, 14)
    );
    assert_eq!(
        attrs(&fs[0], 0),
        [(timezones::TZID, Value::from("Europe/Bucharest"))]
    );
    // A shape without a zone name produces nothing.
    assert!(run_source(TIMEZONES, &[]).is_empty());
}

fn protected(tags: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut all = vec![("type", "boundary"), ("name", "Retezat")];
    all.extend_from_slice(tags);
    all
}

#[test]
fn reserves_from_boundary_relations_are_pois() {
    for tags in [
        protected(&[("boundary", "protected_area"), ("protect_class", "2")]),
        protected(&[("boundary", "national_park")]),
        protected(&[
            ("boundary", "protected_area"),
            ("leisure", "nature_reserve"),
        ]),
    ] {
        assert!(Shortbread::default().keep_relation(&tags), "{tags:?}");
        let f = SourceFeature {
            // 380 km², as Web Mercator has it at 45° north.
            geometry: &Area(760e6),
            ..SourceFeature::new(ElementKind::Relation, 1, &tags, true)
        };
        let fs = run_feature(&f);
        assert_eq!(layers_of(&fs), [pois::ID]);
        assert_eq!((fs[0].kind, fs[0].min_zoom), (GeomKind::Point, 9));
        let a = attrs(&fs[0], 14);
        assert!(a.contains(&(pois::LEISURE, Value::from("nature_reserve"))));
        assert!(a.contains(&(pois::IMPORTANCE, Value::I32(39))));
    }
    // EU habitat sites and unnamed areas are not.
    for tags in [
        protected(&[("boundary", "protected_area"), ("protect_class", "97")]),
        vec![("type", "boundary"), ("boundary", "national_park")],
    ] {
        assert!(!Shortbread::default().keep_relation(&tags), "{tags:?}");
    }
    // Neither does a border become a POI.
    let border = protected(&[("boundary", "administrative"), ("admin_level", "8")]);
    assert!(run(ElementKind::Relation, true, &border).is_empty());
}

#[test]
fn well_known_pois_come_first_and_earlier() {
    let profile = Shortbread {
        importance: Some(Importance::new([(1, 0.52), (2, 0.3)])),
        ..Shortbread::default()
    };
    let poi = |tags: &[(&str, &str)]| {
        let mut out = FeatureCollector::new(14);
        profile.process(
            &SourceFeature::new(ElementKind::Node, 1, tags, false),
            &mut out,
        );
        out.drain().next().unwrap()
    };
    let museum = |item| poi(&[("tourism", "museum"), ("name", "M"), ("wikidata", item)]);
    let (famous, local, unknown) = (museum("Q1"), museum("Q2"), museum("Q3"));
    assert_eq!((famous.min_zoom, famous.sort_key), (11, -52));
    assert_eq!((local.min_zoom, local.sort_key), (14, -30));
    assert_eq!((unknown.min_zoom, unknown.sort_key), (14, 0));
    assert!(attrs(&famous, 14).contains(&(pois::IMPORTANCE, Value::I32(52))));
    assert!(!attrs(&unknown, 14).iter().any(|a| a.0 == pois::IMPORTANCE));
    // An embassy is not as famous as its country, nor a branch as its bank.
    for (key, value) in [
        ("office", "diplomatic"),
        ("amenity", "bank"),
        ("shop", "clothes"),
    ] {
        let f = poi(&[(key, value), ("name", "T"), ("wikidata", "Q1")]);
        assert_eq!((f.min_zoom, f.sort_key), (14, 0), "{key}");
    }
    let chain = [
        ("amenity", "restaurant"),
        ("wikidata", "Q1"),
        ("brand:wikidata", "Q1"),
    ];
    assert_eq!(poi(&chain).sort_key, 0);

    // A famous village goes before a larger town, and keeps its own population.
    let village = [
        ("place", "village"),
        ("population", "4000"),
        ("wikidata", "Q1"),
    ];
    let village = poi(&village);
    let town = poi(&[("place", "town"), ("population", "9000")]);
    assert!(village.sort_key < town.sort_key);
    assert!(attrs(&village, 14).contains(&(place_labels::POPULATION, Value::I64(4000))));
}

#[test]
fn large_parks_come_before_small_ones() {
    let tags = [("leisure", "park"), ("name", "P")];
    let park = |area| {
        let f = SourceFeature {
            geometry: &Area(area),
            ..SourceFeature::new(ElementKind::Way, 1, &tags, true)
        };
        let fs = run_feature(&f);
        let poi = fs.iter().find(|f| f.layer == pois::ID).unwrap();
        (poi.min_zoom, poi.sort_key)
    };
    assert_eq!(park(5e3), (14, 0));
    assert_eq!(park(1e5), (14, -12));
    assert_eq!(park(2e6), (13, -21));
    assert_eq!(park(1e12), (8, -39));
}

/// The indoor features of an element, as their layer, kind and level.
fn run_indoor(
    kind: ElementKind,
    closed: bool,
    tags: &[(&str, &str)],
) -> Vec<(LayerId, String, f64)> {
    let profile = Shortbread {
        indoor: true,
        ..Shortbread::default()
    };
    let mut out = FeatureCollector::new(15);
    profile.process(&SourceFeature::new(kind, 1, tags, closed), &mut out);
    let mut found = Vec::new();
    for f in out.drain().filter(|f| f.layer >= indoor_areas::ID) {
        assert_eq!((f.min_zoom, f.max_zoom), (15, 15));
        let columns = LAYERS[usize::from(f.layer.0)].columns;
        let get = |name: &str| {
            f.attrs
                .iter()
                .find(|a| columns[usize::from(a.col.0)].name == name)
                .map(|a| a.value.clone())
        };
        let (Some(Value::Str(kind)), Some(Value::F64(level))) = (get("kind"), get("level")) else {
            panic!("{f:?} has no kind or level");
        };
        found.push((f.layer, kind.into_string(), level));
    }
    found
}

#[test]
fn indoor_levels_become_one_feature_each() {
    let levels = |tags: &[(&str, &str)]| -> Vec<f64> {
        let tags = [&[("indoor", "area")], tags].concat();
        let fs = run_indoor(ElementKind::Way, true, &tags);
        fs.into_iter().map(|(_, _, level)| level).collect()
    };
    let level = |value| levels(&[("level", value)]);
    assert_eq!(levels(&[]), [0.0]);
    assert_eq!(level("2"), [2.0]);
    assert_eq!(level("-0"), [0.0]);
    assert_eq!(level("0.5"), [0.5]);
    assert_eq!(level("1; 0;1"), [0.0, 1.0]);
    assert_eq!(level("-1,_0,_1"), [-1.0, 0.0, 1.0]);
    assert_eq!(level("0-3"), [0.0, 1.0, 2.0, 3.0]);
    assert_eq!(level("-2--1"), [-2.0, -1.0]);
    assert_eq!(level("1--1"), [-1.0, 0.0, 1.0]);
    assert_eq!(level("0.5-2"), [0.5, 1.0, 2.0]);
    assert_eq!(level("0;2-3"), [0.0, 2.0, 3.0]);
    assert_eq!(level("0;roof"), [0.0]);
    assert_eq!(
        levels(&[("level", "0"), ("repeat_on", "2-3")]),
        [0.0, 2.0, 3.0]
    );
    // Not guessed to be the ground floor.
    for unreadable in ["roof", "", "nan", "inf", "1986", "-", "1-"] {
        assert!(level(unreadable).is_empty(), "{unreadable:?}");
    }
    assert_eq!(level("-200-200").len(), 64);
}

#[test]
fn indoor_layers_by_tags() {
    use ElementKind::{Node, Relation, Way};
    let (areas, lines) = (indoor_areas::ID, indoor_lines::ID);
    let (points, labels) = (indoor_points::ID, indoor_labels::ID);
    let check = |kind, closed, tags: &[(&str, &str)], expected: &[(LayerId, &str)]| {
        let found = run_indoor(kind, closed, tags);
        let found: Vec<_> = found.iter().map(|(l, k, _)| (*l, k.as_str())).collect();
        assert_eq!(found, expected, "{kind:?} {tags:?}");
    };
    check(Way, true, &[("indoor", "room")], &[(areas, "room")]);
    check(
        Relation,
        true,
        &[("indoor", "corridor"), ("ref", "C1")],
        &[(areas, "corridor"), (labels, "corridor")],
    );
    // A shop is named once, on its point.
    check(
        Way,
        true,
        &[("indoor", "room"), ("shop", "books"), ("name", "B")],
        &[(areas, "room"), (points, "shop")],
    );
    // The building around a shop is not a room.
    check(
        Way,
        true,
        &[("building", "yes"), ("shop", "books"), ("level", "0")],
        &[(points, "shop")],
    );
    check(Way, false, &[("indoor", "room")], &[]);
    check(Way, true, &[("indoor", "wall")], &[(lines, "wall")]);
    check(
        Way,
        true,
        &[("indoor", "wall"), ("area", "yes")],
        &[(areas, "wall")],
    );
    // A closed path is a loop unless it says that it is an area.
    let path = [("indoor", "yes"), ("highway", "footway"), ("area", "yes")];
    check(Way, true, &path[..2], &[(lines, "footway")]);
    check(Way, true, &path, &[(areas, "corridor")]);
    check(
        Way,
        false,
        &[
            ("highway", "steps"),
            ("conveying", "forward"),
            ("level", "0"),
        ],
        &[(lines, "escalator")],
    );
    check(
        Way,
        false,
        &[("highway", "steps"), ("conveying", "no"), ("level", "0")],
        &[(lines, "steps")],
    );
    check(
        Way,
        false,
        &[("highway", "corridor")],
        &[(lines, "corridor")],
    );
    check(Node, false, &[("indoor", "door")], &[(points, "door")]);
    check(
        Node,
        false,
        &[("door", "hinged"), ("entrance", "main"), ("level", "0")],
        &[(points, "entrance")],
    );
    check(
        Node,
        false,
        &[("highway", "elevator"), ("level", "0")],
        &[(points, "elevator")],
    );
    // Outdoors, or without a floor to put it on.
    check(
        Node,
        false,
        &[("shop", "books"), ("indoor", "no"), ("level", "0")],
        &[],
    );
    check(Node, false, &[("shop", "books")], &[]);
    check(Node, false, &[("entrance", "main")], &[]);
    check(Way, false, &[("highway", "footway")], &[]);
    check(Way, false, &[("highway", "service"), ("level", "-1")], &[]);
}

#[test]
fn indoor_buildings_carry_their_id_and_floors() {
    let tags = [("building", "yes")];
    let way = SourceFeature::new(ElementKind::Way, 7, &tags, true);
    let relation = SourceFeature::new(ElementKind::Relation, 7, &tags, true);
    assert_eq!((building_id(&way), building_id(&relation)), (14.0, 15.0));
    assert!(is_building(&way) && is_building(&relation));
    assert!(!is_building(&SourceFeature {
        closed: false,
        ..way
    }));
    let tags = [("building", "no")];
    assert!(!is_building(&SourceFeature::new(
        ElementKind::Way,
        7,
        &tags,
        true
    )));

    let mut out = FeatureCollector::new(15);
    let names = [Some("Mall"), None, None];
    indoor_building(14.0, names, &[-1.0, 0.0, 0.5], 100.0, &mut out);
    let f = out.drain().next().unwrap();
    assert_eq!((f.layer, f.min_zoom), (indoor_buildings::ID, 15));
    let attrs: Vec<_> = f.attrs.into_iter().map(|a| (a.col, a.value)).collect();
    assert_eq!(
        attrs,
        [
            (indoor_buildings::BUILDING, Value::F64(14.0)),
            (indoor_buildings::NAME, Value::from("Mall")),
            (indoor_buildings::LEVELS, Value::from("-1;0;0.5")),
        ]
    );
}

#[test]
fn standalone_skips_basemap_pois_even_when_they_have_a_floor() {
    let tags = [("shop", "books"), ("name", "B"), ("level", "2")];
    let shop = SourceFeature::new(ElementKind::Node, 1, &tags, false);
    for indoor in [false, true] {
        let profile = Shortbread {
            indoor,
            standalone: true,
            ..Shortbread::default()
        };
        let mut out = FeatureCollector::new(15);
        profile.process(&shop, &mut out);
        let layers: Vec<_> = out.drain().map(|f| f.layer).collect();
        assert_eq!(layers.contains(&indoor_points::ID), indoor);
        assert!(layers.iter().all(|&id| id >= indoor_areas::ID));
    }
}

#[test]
fn indoor_changes_nothing_in_pois_but_the_level() {
    let poi = |kind, indoor, tags: &[(&str, &str)]| {
        let profile = Shortbread {
            indoor,
            ..Shortbread::default()
        };
        let mut out = FeatureCollector::new(15);
        let closed = kind == ElementKind::Way;
        profile.process(&SourceFeature::new(kind, 1, tags, closed), &mut out);
        let fs: Vec<_> = out.drain().collect();
        let mut found = fs.iter().filter(|f| f.layer == pois::ID);
        let poi = found.next().expect("a POI");
        assert!(found.next().is_none());
        // The level is there exactly when `indoor_points` has the same place.
        let repeated = fs.iter().any(|f| {
            f.layer == indoor_points::ID
                && !f.attrs.iter().any(|a| {
                    let doors = ["door", "entrance", "elevator"].map(Value::from);
                    a.col == indoor_points::KIND && doors.contains(&a.value)
                })
        });
        let mut attrs = attrs(poi, 15);
        let level = attrs.iter().position(|(c, _)| *c == pois::LEVEL);
        assert_eq!(level.is_some(), repeated, "{tags:?}");
        assert!(poi.attrs_at(14).all(|(c, _)| c != pois::LEVEL));
        let level = level.map(|i| attrs.remove(i).1);
        (level, attrs)
    };
    let shop = [("shop", "books"), ("name", "B")];
    let level = |kind, tags: &[(&str, &str)]| {
        let tags = [&shop, tags].concat();
        let (none, before) = poi(kind, false, &tags);
        let (level, after) = poi(kind, true, &tags);
        assert_eq!((none, before), (None, after));
        level
    };
    for kind in [ElementKind::Node, ElementKind::Way] {
        assert_eq!(level(kind, &[]), None);
        assert_eq!(level(kind, &[("level", "1")]), Some(Value::F64(1.0)));
        // Once in `pois`, on the lowest floor.
        assert_eq!(level(kind, &[("level", "2;-1")]), Some(Value::F64(-1.0)));
        assert_eq!(level(kind, &[("indoor", "yes")]), Some(Value::F64(0.0)));
        assert_eq!(level(kind, &[("level", "roof")]), None);
        assert_eq!(level(kind, &[("level", "0"), ("indoor", "no")]), None);
    }
    // Only a door in `indoor_points`, and nothing at all.
    let door = [("door", "yes"), ("level", "0")];
    assert_eq!(level(ElementKind::Node, &door), None);
    let defibrillator = [("emergency", "defibrillator"), ("level", "0")];
    assert_eq!(poi(ElementKind::Node, true, &defibrillator).0, None);
}

/// The only feature of `layer` among `fs`, if any.
fn only(fs: &[EmittedFeature], layer: LayerId) -> Option<&EmittedFeature> {
    let mut found = fs.iter().filter(|f| f.layer == layer);
    let first = found.next();
    assert!(found.next().is_none());
    first
}

fn text(f: &EmittedFeature, col: ColId) -> Option<Value> {
    f.attrs
        .iter()
        .find(|a| a.col == col)
        .map(|a| a.value.clone())
}

#[test]
fn lifts_have_names() {
    let tags = [
        ("aerialway", "magic_carpet"),
        ("name", "Zellerberg"),
        ("name:en", "Zell Hill"),
    ];
    let fs = run(ElementKind::Way, false, &tags);
    let lift = only(&fs, aerialways::ID).unwrap();
    let value = |col| text(lift, col);
    assert_eq!(value(aerialways::KIND), Some("magic_carpet".into()));
    assert_eq!(value(aerialways::NAME), Some("Zellerberg".into()));
    assert_eq!(value(aerialways::NAME_EN), Some("Zell Hill".into()));
    assert_eq!(value(aerialways::NAME_DE), None);
}

#[test]
fn closed_pistes_are_areas_unless_they_can_be_loops() {
    let layer = |kind, closed, tags: &[(&str, &str)]| {
        let fs = run(kind, closed, tags);
        assert!(fs.len() <= 1, "{tags:?}");
        fs.first().map(|f| (f.layer, f.min_zoom))
    };
    let area = Some((piste_areas::ID, 12));
    let line = Some((piste_lines::ID, 12));
    for (value, closed_way) in [
        ("downhill", area),
        ("snow_park", area),
        ("nordic", line),
        ("sled", line),
    ] {
        let tag = ("piste:type", value);
        assert_eq!(layer(ElementKind::Way, false, &[tag]), line);
        assert_eq!(layer(ElementKind::Way, true, &[tag]), closed_way);
        assert_eq!(layer(ElementKind::Way, true, &[tag, ("area", "yes")]), area);
        assert_eq!(layer(ElementKind::Way, true, &[tag, ("area", "no")]), line);
        assert_eq!(layer(ElementKind::Relation, true, &[tag]), area);
        assert_eq!(layer(ElementKind::Node, false, &[tag]), None);
    }
    for value in ["alpine", "no", "yes"] {
        let tag = ("piste:type", value);
        assert_eq!(layer(ElementKind::Way, false, &[tag]), None, "{value}");
    }
}

/// The kind, difficulty, name and ref of the piste line of a way in `relations`.
fn piste(tags: &[(&str, &str)], relations: &[&[(&str, &str)]]) -> Option<[String; 4]> {
    let owned: Vec<Vec<(Box<str>, Box<str>)>> = relations
        .iter()
        .map(|tags| tags.iter().map(|&(k, v)| (k.into(), v.into())).collect())
        .collect();
    let relations: Vec<RelationRef<'_>> = owned
        .iter()
        .map(|tags| RelationRef {
            id: 1,
            role: "",
            tags,
        })
        .collect();
    let fs = run_feature(&SourceFeature {
        relations: &relations,
        ..SourceFeature::new(ElementKind::Way, 1, tags, false)
    });
    let line = only(&fs, piste_lines::ID)?;
    let columns = [
        piste_lines::KIND,
        piste_lines::DIFFICULTY,
        piste_lines::NAME,
        piste_lines::REF,
    ];
    Some(columns.map(|col| match text(line, col) {
        Some(Value::Str(s)) => s.to_string(),
        None => String::new(),
        Some(other) => panic!("{other:?}"),
    }))
}

#[test]
fn pistes_take_missing_tags_from_their_route() {
    let expect = |tags: &[(&str, &str)], relations: &[&[(&str, &str)]], expected: [&str; 4]| {
        let found = piste(tags, relations);
        assert_eq!(found, Some(expected.map(String::from)), "{tags:?}");
    };
    let route: &[_] = &[
        ("type", "route"),
        ("route", "ski"),
        ("piste:type", "downhill"),
        ("piste:difficulty", "easy"),
        ("name", "Drumul Roșu"),
        ("ref", "3"),
    ];
    let downhill = ("piste:type", "downhill");
    let road = [("highway", "track"), ("name", "Forest Rd"), ("ref", "DJ1")];

    let own = [
        downhill,
        ("piste:difficulty", "advanced"),
        ("name", "Lupului"),
        ("ref", "1"),
    ];
    expect(&own, &[], ["downhill", "advanced", "Lupului", "1"]);
    expect(&own, &[route], ["downhill", "advanced", "Lupului", "1"]);
    // The name and ref of a road are not those of the piste on it.
    let on_road = [&[downhill][..], &road].concat();
    expect(&on_road, &[], ["downhill", "", "", ""]);
    let from_route = ["downhill", "easy", "Drumul Roșu", "3"];
    expect(&on_road, &[route], from_route);
    let prefixed = [&on_road[..], &[("piste:name", "A"), ("piste:ref", "9")]].concat();
    expect(&prefixed, &[route], ["downhill", "easy", "A", "9"]);
    // The way may leave everything to the route.
    expect(&road, &[route], from_route);

    // A route of another kind, and one that only passes along a lift.
    let nordic = [("piste:type", "nordic;hike")];
    expect(&nordic, &[route], ["nordic", "", "", ""]);
    assert_eq!(piste(&[("aerialway", "gondola")], &[route]), None);
    // A whole resort.
    let site = &[("type", "site"), downhill, ("name", "Poiana Brașov")];
    expect(&[downhill], &[site], ["downhill", "", "", ""]);
    let profile = Shortbread::default();
    assert!(profile.keep_relation(route));
    assert!(!profile.keep_relation(site));
}

#[test]
fn golf_courses_have_areas_holes_and_pins() {
    use ElementKind::{Node, Relation, Way};
    let mut order = Vec::new();
    for (value, kind) in [
        ("rough", "rough"),
        ("driving_range", "driving_range"),
        ("fairway", "fairway"),
        ("tee", "tee"),
        ("green", "green"),
        ("lateral_water_hazard", "water_hazard"),
        ("bunker", "bunker"),
    ] {
        for element in [Way, Relation] {
            let fs = run(element, true, &[("golf", value)]);
            assert_eq!(fs.len(), 1);
            let area = only(&fs, golf_areas::ID).unwrap();
            assert_eq!(area.min_zoom, 14);
            assert_eq!(text(area, golf_areas::KIND), Some(kind.into()));
            order.push(area.sort_key);
        }
        assert!(run(Node, false, &[("golf", value)]).is_empty());
    }
    assert!(order.is_sorted());

    let hole = [("golf", "hole"), ("ref", "7"), ("par", "4")];
    let fs = run(Way, false, &hole);
    let line = only(&fs, golf_holes::ID).unwrap();
    assert_eq!(text(line, golf_holes::REF), Some("7".into()));
    assert_eq!(text(line, golf_holes::PAR), Some(Value::I32(4)));
    let label = only(&fs, golf_labels::ID).unwrap();
    assert_eq!(label.kind, GeomKind::Point);
    assert_eq!(text(label, golf_labels::REF), Some("7".into()));
    let fs = run(Way, false, &[("golf", "hole"), ("par", "4-5")]);
    assert!(only(&fs, golf_labels::ID).is_none());
    assert_eq!(text(&fs[0], golf_holes::PAR), None);

    let fs = run(Node, false, &[("golf", "pin"), ("ref", "7")]);
    let pin = only(&fs, golf_pins::ID).unwrap();
    assert_eq!(text(pin, golf_pins::REF), Some("7".into()));
    for element in [Node, Way] {
        assert!(run(element, false, &[("golf", "cartpath")]).is_empty());
    }
}
