use super::*;
use i_overlay::{
    core::fill_rule::FillRule,
    float::simplify::SimplifyShape,
    mesh::float::{outline::offset::OutlineOffset, style::OutlineStyle},
};
use rustile_core::{EXTENT, TileGeom, lon_lat_to_world};
use rustile_geom::{RenderOptions, WorldGeom, polygons_area, render};

const BACKWARD: StreetPart = StreetPart {
    kind: PartKind::Driving(Direction::Backward),
    width: 3.0,
};
const FORWARD: StreetPart = StreetPart {
    kind: PartKind::Driving(Direction::Forward),
    width: 3.0,
};
const STREET: [StreetPart; 3] = [
    BACKWARD,
    FORWARD,
    StreetPart {
        kind: PartKind::Sidewalk,
        width: 1.5,
    },
];

fn frame() -> Frame {
    Frame::new(lon_lat_to_world(26.1, 44.43))
}

fn east(length: f64) -> Ring {
    frame().line(&[[0., 0.], [length, 0.]])
}

fn local(polys: &[Polygon]) -> Vec<Polygon> {
    let f = frame();
    polys
        .iter()
        .map(|poly| {
            poly.iter()
                .map(|ring| ring.iter().map(|&p| f.local(p)).collect())
                .collect()
        })
        .collect()
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 0.001, "{a} != {b}");
}

#[test]
fn strips_follow_width_and_left_is_north() {
    let shapes = build(&east(100.), &STREET, 3., false, [0., 0.]).unwrap();
    assert_eq!(shapes.parts.len(), 3);
    close(polygons_area(&local(&shapes.surface)), 750.);
    for (part, (area, y)) in shapes
        .parts
        .iter()
        .zip([(300., 1.5), (300., -1.5), (150., -3.75)])
    {
        let polygons = local(part);
        close(polygons_area(&polygons), area);
        let ring = &polygons[0][0];
        assert_eq!(ring.len(), 4);
        close(ring.iter().map(|p| p[1]).sum::<f64>() / 4., y);
    }
}

#[test]
fn trimmed_ends_are_square() {
    let shapes = build(&east(100.), &STREET, 3., false, [10., 20.]).unwrap();
    for (edge, y) in shapes.edges.iter().zip([3., -4.5]) {
        for (&p, x) in edge.iter().zip([10., 80.]) {
            let point = frame().local(p);
            close(point[0], x);
            close(point[1], y);
        }
    }
    close(polygons_area(&local(&shapes.surface)), 525.);
}

#[test]
fn short_streets_fill_the_gap_between_junctions() {
    assert!(build(&east(0.2), &STREET, 3., false, [10., 10.]).is_none());
    let shapes = build(&east(0.9), &STREET, 3., false, [10., 0.]).unwrap();
    close(polygons_area(&local(&shapes.surface)), 0.495 * 7.5);
}

#[test]
fn center_marking_only_between_opposing_lanes() {
    let shapes = build(&east(100.), &STREET, 3., true, [0., 0.]).unwrap();
    assert_eq!(shapes.markings.len(), 1);
    let (kind, line) = &shapes.markings[0];
    assert_eq!(*kind, MarkingKind::Center);
    for &p in line {
        close(frame().local(p)[1], 0.);
    }
    assert!(shapes.oneway.is_none());
}

#[test]
fn reverse_oneway_follows_traffic_after_trimming() {
    let shapes = build(&east(100.), &[BACKWARD; 2], 3., true, [10., 5.]).unwrap();
    let line = shapes.oneway.unwrap();
    close(frame().local(line[0])[0], 95.);
    close(frame().local(line[1])[0], 10.);
    assert_eq!(shapes.markings[0].0, MarkingKind::Lane);
}

#[test]
fn hairpin_keeps_simple_rings() {
    let line = frame().line(&[[0., 0.], [50., 0.], [0., 15.]]);
    let shapes = build(&line, &STREET, 3., false, [0., 0.]).unwrap();
    for part in shapes.parts.iter().chain([&shapes.surface]) {
        let polygons = local(part);
        assert!(polygons_area(&polygons) > 0.);
        let clean = polygons.simplify_shape(FillRule::EvenOdd);
        assert_eq!(polygons.len(), clean.len());
        close(polygons_area(&polygons), polygons_area(&clean));
    }
}

#[test]
fn right_angle_has_a_filled_outer_corner_and_no_inner_overlap() {
    let line = frame().line(&[[0., 0.], [10., 0.], [10., 0.], [10., 10.]]);
    let shapes = build(&line, &STREET[..2], 3., true, [0., 0.]).unwrap();
    close(polygons_area(&local(&shapes.parts[0])), 51.);
    close(polygons_area(&local(&shapes.parts[1])), 69.);
    close(polygons_area(&local(&shapes.surface)), 120.);
}

#[test]
fn piata_victoriei_renders_four_lanes_at_z15() {
    // OpenStreetMap contributors, way 22878024, Piața Victoriei, Bucharest.
    let line = [
        (26.086_142_5, 44.451_904_1),
        (26.086_199_6, 44.451_930_7),
        (26.086_242_1, 44.451_957_3),
        (26.086_269_0, 44.451_982_0),
        (26.086_302_9, 44.452_027_8),
        (26.086_323_9, 44.452_073_9),
        (26.086_340_2, 44.452_120_0),
        (26.086_352_9, 44.452_166_4),
        (26.086_361_0, 44.452_211_9),
        (26.086_364_2, 44.452_244_9),
        (26.086_365_0, 44.452_287_1),
    ]
    .map(|(lon, lat)| lon_lat_to_world(lon, lat));
    let shapes = build(&line, &[FORWARD; 4], 6., true, [0., 0.]).unwrap();
    let opts = RenderOptions {
        extent: EXTENT,
        buffer: 64.,
        tolerance: 1.,
        min_size: 0.,
    };
    assert_eq!(shapes.parts.len(), 4);
    assert_eq!(shapes.markings.len(), 3);
    for part in shapes.parts.into_iter().chain([shapes.surface]) {
        let mut count = 0;
        render(&WorldGeom::Polygons(part), 15, &opts, |_, geom| {
            let TileGeom::Polygons(polygons) = geom else {
                panic!("expected polygons")
            };
            count += polygons.len();
        });
        assert!(count > 0);
    }
}

#[test]
fn near_reversal_keeps_markings_on_the_road() {
    let line = frame().line(&[[0., 0.], [10., 0.], [0., 0.01]]);
    let shapes = build(&line, &[FORWARD; 4], 6., true, [0., 0.]).unwrap();
    for (_, marking) in shapes.markings {
        for p in marking {
            let [x, y] = frame().local(p);
            assert!((-6.0..=16.0).contains(&x) && y.abs() < 6.1);
        }
    }
}

#[test]
fn repeated_nodes_and_zero_length_ways_are_skipped() {
    assert!(build(&east(0.), &STREET, 3., false, [0., 0.]).is_none());
    let line = frame().line(&[[0., 0.], [5., 0.], [5., 0.], [5., 10.]]);
    let shapes = build(&line, &STREET, 3., false, [6., 1.]).unwrap();
    close(polygons_area(&local(&shapes.surface)), 8. * 7.5);
}

fn road(tags: &[(&str, &str)]) -> CrossSection {
    let mut tags = tags.to_vec();
    tags.push(("highway", "residential"));
    CrossSection::read(&tags).unwrap()
}

#[test]
fn strips_follow_osm_side_order_and_preserve_the_travel_center() {
    use PartKind::{CycleLane, CycleTrack, Parking, Sidewalk};
    let section = road(&[
        ("lanes", "2"),
        ("sidewalk", "both"),
        ("sidewalk:left", "separate"),
        ("cycleway:left", "track"),
        ("parking:both", "lane"),
        ("cycleway:right", "lane"),
    ]);
    let parking = Parking(ParkingOrientation::Parallel);
    assert_eq!(
        section.parts.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [
            CycleTrack(Direction::Backward),
            parking,
            BACKWARD.kind,
            FORWARD.kind,
            CycleLane(Direction::Forward),
            parking,
            Sidewalk
        ]
    );
    close(section.line_offset, 7.2);
    let shapes = section.render(&east(23.), &Approaches::default()).unwrap();
    assert!(shapes.markings.iter().any(|m| m.0 == MarkingKind::Cycle));
    close(polygons_area(&local(&shapes.parts[6])), 34.5);
    let separate = road(&[("highway", "footway"), ("footway", "sidewalk")]);
    assert_eq!(separate.parts[0].kind, Sidewalk);
}

#[test]
fn parking_bays_follow_the_curb_and_leave_end_margins() {
    let section = road(&[
        ("oneway", "yes"),
        ("parking:lane:right", "parallel"),
        ("parking:right:width", "2"),
    ]);
    let shapes = section.render(&east(23.), &Approaches::default()).unwrap();
    assert_eq!(shapes.markings.len(), 5);
    for (i, (kind, line)) in shapes.markings.iter().enumerate() {
        assert_eq!(*kind, MarkingKind::ParkingSpace);
        close(frame().local(line[0])[0], 0.5 + 5.5 * i as f64);
        close(frame().local(line[0])[1], -1.5);
        close(frame().local(line[1])[1], -3.5);
    }
    let short = section.render(&east(5.), &Approaches::default()).unwrap();
    assert_eq!(short.markings.len(), 0);
    let diagonal = road(&[
        ("oneway", "yes"),
        ("parking:right", "lane"),
        ("parking:right:orientation", "diagonal"),
    ]);
    let line = &diagonal
        .render(&east(30.), &Approaches::default())
        .unwrap()
        .markings[0]
        .1;
    close(
        frame().local(line[1])[0] - frame().local(line[0])[0],
        4.5 / 60_f64.to_radians().tan(),
    );
    close(frame().local(line[1])[1], -6.);
}

#[test]
fn center_turn_and_contraflow() {
    let section = road(&[
        ("lanes", "3"),
        ("lanes:both_ways", "1"),
        ("turn:lanes:both_ways", "left"),
    ]);
    assert_eq!(section.parts[1].kind, PartKind::Turn);
    assert_eq!(section.turns[1].as_deref(), Some("left"));
    let shapes = section.render(&east(60.), &Approaches::default()).unwrap();
    assert_eq!(shapes.markings.len(), 2);
    assert!(shapes.markings.iter().all(|m| m.0 == MarkingKind::Center));
    let bike = road(&[("oneway", "yes"), ("cycleway", "opposite_lane")]);
    assert_eq!(bike.parts[0].kind, PartKind::CycleLane(Direction::Backward));
    assert_eq!(bike.parts.len(), 2);
}

#[test]
fn turn_arrows_obey_traffic_and_intersection_direction() {
    let section = road(&[
        ("lanes", "3"),
        ("turn:lanes:backward", "through;left;reverse|right"),
        ("turn:lanes:forward", "through"),
    ]);
    let ctx = Approaches {
        arms: [3, 2],
        trims: [4., 0.],
        ..Approaches::default()
    };
    let shapes = section.render(&east(100.), &ctx).unwrap();
    // Two per lane: before the junction at the start, and before the split at the end.
    assert_eq!(shapes.arrows.len(), 6);
    assert_eq!(shapes.arrows[0].turn, "right");
    assert_eq!(shapes.arrows[2].turn, "left;through");
    close(shapes.arrows[0].bearing, 270.);
    close(frame().local(shapes.arrows[0].point)[0], 9.5);
    close(frame().local(shapes.arrows[1].point)[0], 39.5);
}

#[test]
fn signals_stop_incoming_lanes_and_clear_crossings() {
    let section = road(&[("cycleway", "lane"), ("parking:right", "lane")]);
    let stops = |x, dir, trims, crossings: &[Ring]| {
        let signal = Signal {
            structure: Structure::default(),
            point: frame().world([x, 0.]),
            direction: dir,
        };
        let ctx = Approaches {
            arms: [2, 3],
            trims,
            signals: &[signal],
            crossings,
        };
        section
            .render(&east(100.), &ctx)
            .unwrap()
            .markings
            .into_iter()
            .filter(|m| m.0 == MarkingKind::Stop)
            .map(|m| m.1.into_iter().map(|p| frame().local(p)).collect::<Ring>())
            .collect::<Vec<_>>()
    };
    let both = stops(50., None, [0., 0.], &[]);
    assert_eq!(both.len(), 2);
    close(both[0][0][0], 49.);
    close(both[0][0][1], 0.);
    close(both[0][1][1], -3.);
    close(both[1][0][0], 51.);
    close(both[1][0][1], 3.);
    let at_node = stops(100., None, [0., 8.], &[]);
    assert_eq!(at_node.len(), 1);
    close(at_node[0][0][0], 91.5);
    let zebra = frame().line(&[[48., -5.], [48., 5.]]);
    let before = stops(48., Some(Direction::Forward), [0., 0.], &[zebra]);
    assert_eq!(before.len(), 1);
    close(before[0][0][0], 45.75);
}

#[test]
fn tapered_continuation_pairs_center_and_sidewalk_edges() {
    let a = road(&[("lanes", "2"), ("sidewalk", "both")]);
    let b = road(&[("lanes", "3"), ("sidewalk", "both")]);
    let first = frame().line(&[[-50., 0.], [0., 0.]]);
    let second = east(50.);
    let result = junction(&[
        Arm {
            line: &first,
            section: &a,
            at_start: false,
            beyond: None,
        },
        Arm {
            line: &second,
            section: &b,
            at_start: true,
            beyond: None,
        },
    ])
    .unwrap();
    close(result.trims[0], 6.01);
    assert_eq!(result.strips.len(), 2);
    assert_eq!(result.markings.len(), 1);
    let (kind, line) = &result.markings[0];
    assert_eq!(*kind, MarkingKind::Center);
    assert_eq!(line.len(), 13);
    close(frame().local(line[0])[1], 0.);
    close(frame().local(line[12])[1], 1.5);
}

#[test]
fn four_arms_have_rounded_sidewalk_corners_and_clear_asphalt() {
    let section = road(&[("lanes", "2"), ("sidewalk", "both")]);
    let lines =
        [[50., 0.], [-50., 0.], [0., 50.], [0., -50.]].map(|end| frame().line(&[[0., 0.], end]));
    let arms = lines.each_ref().map(|line| Arm {
        line,
        section: &section,
        at_start: true,
        beyond: None,
    });
    let result = junction(&arms).unwrap();
    for cut in result.trims {
        // A 5 m curb radius beside the 3 m half-width. The sidewalk shares its centre.
        close(cut, 8.);
    }
    assert_eq!(result.markings.len(), 0);
    assert!(polygons_area(&local(&result.sidewalk)) > 0.);
    assert!(polygons_area(&local(&result.carriageway)) > 16. * 6. * 2. - 36.);
}

#[test]
fn bucharest_oblique_intersection_covers_every_approach() {
    // OSM node 1340445076 from ThroughJunctionTest.
    let origin = lon_lat_to_world(26.098_296_7, 44.444_006_8);
    let frame = Frame::new(origin);
    let lines = [
        [lon_lat_to_world(26.098_331_6, 44.443_936), origin],
        [origin, lon_lat_to_world(26.098_122_5, 44.443_919_4)],
        [origin, lon_lat_to_world(26.098_216_1, 44.444_166_9)],
        [lon_lat_to_world(26.098_365, 44.444_064_5), origin],
    ];
    let primary = road(&[
        ("highway", "primary"),
        ("oneway", "yes"),
        ("lanes", "4"),
        ("sidewalk", "right"),
    ]);
    let tertiary = road(&[("oneway", "yes"), ("lanes", "2")]);
    let sidewalks = road(&[("oneway", "yes"), ("lanes", "2"), ("sidewalk", "both")]);
    let sections = [&primary, &tertiary, &primary, &sidewalks];
    let arms = [0, 1, 2, 3].map(|i| Arm {
        line: &lines[i],
        section: sections[i],
        at_start: i == 1 || i == 2,
        beyond: None,
    });
    let result = junction(&arms).unwrap();
    for (i, &half) in [7., 3., 7., 3.].iter().enumerate() {
        let end = frame.local(lines[i][usize::from(arms[i].at_start)]);
        let (p, d) = markings::sample(&[[0., 0.], end], result.trims[i] - 0.01);
        for j in -50..=50 {
            let probe = frame.world(markings::beside(p, d, (half - 0.2) * f64::from(j) / 50.));
            assert!(
                result
                    .carriageway
                    .iter()
                    .any(|poly| rustile_geom::point_in_ring(probe, &poly[0])
                        && !poly[1..]
                            .iter()
                            .any(|ring| rustile_geom::point_in_ring(probe, ring))),
                "arm {i} across {j}"
            );
        }
    }
}

#[test]
fn angled_sidewalk_ends_never_reach_the_road_center() {
    let section = road(&[
        ("lanes", "4"),
        ("sidewalk", "both"),
        ("cycleway", "lane"),
        ("parking:both", "lane"),
    ]);
    for y in [-4., -1., 1., 4.] {
        let line = frame().line(&[[0., 0.], [95., y]]);
        let shapes = section
            .render(
                &line,
                &Approaches {
                    trims: [12., 0.],
                    ..Approaches::default()
                },
            )
            .unwrap();
        for i in [0, section.parts.len() - 1] {
            let strip = local(&shapes.parts[i]);
            assert_eq!(strip.len(), 1);
            assert_eq!(strip[0][0].len(), 4);
            for &[x, h] in &strip[0][0] {
                let lateral = (95. * h - y * x) / 95_f64.hypot(y);
                assert!(lateral.abs() > 9.69);
            }
        }
    }
}

#[test]
fn shared_nodes_use_the_same_trim_for_stops_lanes_and_junctions() {
    let section = road(&[
        ("lanes", "2"),
        ("turn:lanes:backward", "right"),
        ("sidewalk", "both"),
    ]);
    let lines =
        [[60., 0.], [-60., 0.], [0., 60.], [0., -60.]].map(|end| frame().line(&[[0., 0.], end]));
    let signals = [Signal::read(lines[0][0], &[("highway", "traffic_signals")]).unwrap()];
    let segments = [0, 1, 2, 3].map(|i| RoadSegment {
        nodes: [if i == 3 { 2 } else { 1 }, 10 + i as i64],
        line: &lines[i],
        section: &section,
        signals: &signals,
        crossings: &[],
    });
    let network = render_network(&segments);
    assert_eq!(network.junctions.len(), 1);
    let trim = network.junctions[&1].trims[0];
    let first = network.roads[0].as_ref().unwrap();
    close(frame().local(first.edges[0][0])[0], trim);
    let stop = first
        .markings
        .iter()
        .find(|m| m.0 == MarkingKind::Stop)
        .unwrap();
    close(frame().local(stop.1[0])[0], trim + 0.5);
    close(frame().local(first.arrows[0].point)[0], trim + 5.5);
    assert_eq!(network.roads[3].as_ref().unwrap().arrows.len(), 0);
}

#[test]
fn fork_carries_the_divider_to_where_the_branches_part() {
    let trunk = road(&[("bridge", "yes"), ("oneway", "yes"), ("lanes", "2")]);
    let branch = road(&[("bridge", "yes"), ("oneway", "yes"), ("lanes", "1")]);
    let lines = [
        frame().line(&[[-100., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [100., 20.]]),
        frame().line(&[[0., 0.], [100., -20.]]),
    ];
    let arms = [0, 1, 2].map(|i| Arm {
        line: &lines[i],
        section: if i == 0 { &trunk } else { &branch },
        at_start: i != 0,
        beyond: None,
    });
    let result = junction(&arms).unwrap();
    assert!(result.edges.len() >= 2);
    for line in &result.edges {
        for pair in line.windows(2) {
            let [a, b] = [pair[0], pair[1]].map(|p| frame().local(p));
            // No parapet across the incoming carriageway.
            assert!(a[0] > 0. || (a[0] - b[0]).abs() > 0.001);
        }
    }
    let [(MarkingKind::Lane, shared)] = result.markings.as_slice() else {
        panic!("{:?}", result.markings);
    };
    close(frame().local(shared[0])[0], -result.trims[0]);
    assert!(shared.iter().all(|&p| frame().local(p)[1].abs() < 0.01));
    assert!(frame().local(*shared.last().unwrap())[0] > 0.);
}

#[test]
fn busways_reuse_counted_lanes_or_add_an_outer_lane() {
    use Direction::{Backward, Forward};
    use PartKind::Bus;
    let counted = road(&[
        ("lanes", "3"),
        ("oneway", "yes"),
        ("busway", "lane"),
        ("turn:lanes", "left|through|right"),
    ]);
    assert_eq!(counted.parts.len(), 3);
    assert_eq!(counted.parts[2].kind, Bus(Forward));
    assert_eq!(counted.turns[2].as_deref(), Some("right"));
    let shapes = counted.render(&east(80.), &Approaches::default()).unwrap();
    assert_eq!(shapes.markings[1].0, MarkingKind::Bus);
    let additional = road(&[("busway:both", "lane")]);
    assert_eq!(
        additional.parts.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [Bus(Backward), BACKWARD.kind, FORWARD.kind, Bus(Forward)]
    );
    let contra = road(&[("oneway", "yes"), ("busway", "opposite_lane")]);
    assert_eq!(contra.parts[0].kind, Bus(Backward));
    assert_eq!(contra.parts[1].kind, FORWARD.kind);
}

#[test]
fn per_lane_bus_tags_do_not_duplicate_busways() {
    use PartKind::Bus;
    let section = road(&[
        ("lanes", "4"),
        ("bus:lanes:forward", "|designated"),
        ("psv:lanes:backward", "|designated"),
        ("busway:both", "lane"),
    ]);
    assert_eq!(section.parts.len(), 4);
    assert_eq!(section.parts[0].kind, Bus(Direction::Backward));
    assert_eq!(section.parts[3].kind, Bus(Direction::Forward));
    let dedicated = road(&[("highway", "busway"), ("oneway", "yes")]);
    assert_eq!(dedicated.parts[0].kind, Bus(Direction::Forward));
}

#[test]
fn unmarked_and_cycle_only_crossings_do_not_get_stripes() {
    for tag in [
        ("crossing", "no"),
        ("crossing", "informal"),
        ("crossing", "unmarked"),
        ("crossing:markings", "no"),
        ("highway", "cycleway"),
    ] {
        assert!(Crossing::read(1, &east(10.), &[("footway", "crossing"), tag]).is_none());
    }
}

#[test]
fn crossings_stop_at_curbs_and_extend_from_a_midway_node() {
    let section = road(&[("sidewalk", "both"), ("cycleway", "track")]);
    let line = east(100.);
    let segments = [RoadSegment {
        nodes: [1, 2],
        line: &line,
        section: &section,
        signals: &[],
        crossings: &[],
    }];
    let crossings = [
        (50., -8., 8.),
        (50., -8., 0.),
        (100., -8., 0.),
        (50., 20., 30.),
        (50., 0., 8.),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (x, a, b))| {
        Crossing::read(
            i as i64,
            &frame().line(&[[x, a], [x, b]]),
            &[("footway", "crossing")],
        )
        .unwrap()
    })
    .collect::<Vec<_>>();
    let result = render_network_with_crossings(&segments, &crossings);
    assert_eq!(result.crossings.len(), 4);
    for (stripe, (id, length)) in result
        .crossings
        .iter()
        .zip([(0, 6.), (1, 6.), (2, 3.), (4, 6.)])
    {
        assert_eq!(stripe.way_id, id);
        assert_eq!(stripe.lines.len(), 1);
        close(line_length(&stripe.lines[0]) * frame().scale, length);
    }
}

#[test]
fn diagonal_zebra_paint_stays_on_the_asphalt_at_a_road_end() {
    let section = road(&[("lanes", "2"), ("sidewalk", "both")]);
    let line = east(50.);
    let segments = [RoadSegment {
        nodes: [1, 2],
        line: &line,
        section: &section,
        signals: &[],
        crossings: &[],
    }];
    let crossing = Crossing::read(
        1,
        &frame().line(&[[-4., -6.], [8., 6.]]),
        &[("footway", "crossing")],
    )
    .unwrap();
    let result = render_network_with_crossings(&segments, &[crossing]);
    let paint = local(&result.crossings[0].polygons);
    assert!(paint.len() >= 5);
    assert!(
        paint
            .iter()
            .flatten()
            .flatten()
            .all(|&[x, y]| x >= 0. && y.abs() <= 3.)
    );
    // The full width of a diagonal stripe would extend past the square end.
    assert!(paint.iter().any(|p| p[0].len() > 4));
}

#[test]
fn stripes_leave_islands_clear_and_move_stop_lines_back() {
    let section = road(&[("lanes", "2"), ("oneway", "yes"), ("busway", "lane")]);
    let lines = [0., 10.].map(|y| frame().line(&[[0., y], [100., y]]));
    let signals = [Signal {
        structure: Structure::default(),
        point: frame().world([48., 0.]),
        direction: None,
    }];
    let segments = [0, 1].map(|i| RoadSegment {
        nodes: [i as i64, i as i64 + 2],
        line: &lines[i],
        section: &section,
        signals: &signals,
        crossings: &[],
    });
    let crossing = Crossing {
        structure: Structure::default(),
        way_id: 7,
        line: frame().line(&[[48., -9.], [48., 19.]]),
        at: None,
        mapped: true,
    };
    // A crossing node only stripes the carriageway it sits on, not the one across the island.
    let node = Crossing {
        at: Some(frame().world([48., 10.])),
        mapped: true,
        ..crossing.clone()
    };
    let network = render_network_with_crossings(&segments, &[crossing, node]);
    assert_eq!(network.crossings[0].lines.len(), 2);
    let paint = local(&network.crossings[0].polygons);
    assert_eq!(paint.len(), 12);
    close(polygons_area(&paint), 18.);
    assert!(
        paint
            .iter()
            .flatten()
            .flatten()
            .all(|&[_, y]| y <= 3. || y >= 7.)
    );
    assert_eq!(network.crossings[1].polygons.len(), 6);
    for line in &network.crossings[0].lines {
        close(line_length(line) * frame().scale, 6.);
    }
    assert_eq!(network.crossings[1].lines.len(), 1);
    close(
        frame().local(network.crossings[1].lines[0][0])[1].round(),
        7.,
    );
    let bar = network.roads[0]
        .as_ref()
        .unwrap()
        .markings
        .iter()
        .find(|m| m.0 == MarkingKind::Stop)
        .unwrap();
    close(frame().local(bar.1[0])[0], 45.75);
    close(line_length(&bar.1) * frame().scale, 6.);
}

#[test]
fn zebra_stripes_use_the_final_junction_footprint() {
    let section = road(&[("lanes", "2"), ("sidewalk", "both")]);
    let line = east(50.);
    let segments = [RoadSegment {
        nodes: [1, 2],
        line: &line,
        section: &section,
        signals: &[],
        crossings: &[],
    }];
    let ctx = Approaches {
        trims: [10., 0.],
        ..Approaches::default()
    };
    let crossing = Crossing {
        structure: Structure::default(),
        way_id: 8,
        line: frame().line(&[[5., -8.], [5., 8.]]),
        at: None,
        mapped: true,
    };
    let mut junctions = std::collections::BTreeMap::new();
    assert!(
        crossing
            .clip(&segments, std::slice::from_ref(&ctx), &junctions)
            .is_none()
    );
    let ring = frame().line(&[[0., -2.], [10., -2.], [10., 2.], [0., 2.]]);
    junctions.insert(
        1,
        Junction {
            carriageway: vec![vec![ring]],
            ..Junction::default()
        },
    );
    let stripes = crossing.clip(&segments, &[ctx], &junctions).unwrap();
    assert_eq!(stripes.lines.len(), 1);
    close(line_length(&stripes.lines[0]) * frame().scale, 4.);
}

#[test]
fn titulescu_driveways_keep_a_connection_to_the_main_road() {
    // OSM ways 828356534 and 1178769394 meet Șoseaua Nicolae Titulescu
    // just 4.4 m apart. The corners reach past the short piece between them.
    let main = road(&[
        ("highway", "primary"),
        ("lanes", "2"),
        ("oneway", "yes"),
        ("width", "9"),
        ("sidewalk", "right"),
    ]);
    let service = road(&[("highway", "service")]);
    let west = lon_lat_to_world(26.083_423_2, 44.452_253_5);
    let east = lon_lat_to_world(26.083_478_8, 44.452_255_5);
    let lines = [
        vec![lon_lat_to_world(26.083_640_6, 44.452_261_3), east],
        vec![east, west],
        vec![west, lon_lat_to_world(26.083_133_5, 44.452_249_6)],
        vec![
            lon_lat_to_world(26.082_880_5, 44.452_63),
            lon_lat_to_world(26.083_243, 44.452_379_9),
            lon_lat_to_world(26.083_315_7, 44.452_328_9),
            west,
        ],
        vec![
            east,
            lon_lat_to_world(26.083_375_4, 44.452_327_6),
            lon_lat_to_world(26.083_331_6, 44.452_358_5),
            lon_lat_to_world(26.082_873_8, 44.452_680_7),
        ],
    ];
    let nodes = [[1, 2], [2, 3], [3, 4], [5, 3], [2, 6]];
    let segments = [0, 1, 2, 3, 4].map(|i| RoadSegment {
        nodes: nodes[i],
        line: &lines[i],
        section: if i < 3 { &main } else { &service },
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    assert!(network.junctions.contains_key(&2) && network.junctions.contains_key(&3));
    let areas = network
        .junctions
        .values()
        .map(|j| &j.carriageway)
        .chain(network.roads.iter().flatten().map(|r| &r.surface))
        .flat_map(|areas| local(areas))
        .collect::<Vec<_>>();
    // One connected surface from every road end to every other.
    let joined = areas
        .simplify_shape(FillRule::NonZero)
        .outline(&OutlineStyle::new(0.02));
    assert_eq!(joined.len(), 1);
}

#[test]
fn structures_follow_osm_overrides_and_shared_arm_tags() {
    use StructureKind::{Bridge, Covered, Ground, Tunnel};
    let viaduct = road(&[("bridge", "viaduct"), ("layer", "7")]).structure;
    assert_eq!(viaduct.kind, Bridge);
    assert_eq!(viaduct.subtype.as_deref(), Some("viaduct"));
    assert_eq!(viaduct.layer, 5);
    let bridge = road(&[("bridge", "yes")]).structure;
    assert_eq!(bridge.level(), 1);
    let shared = Structure::shared([&bridge, &viaduct].into_iter());
    assert_eq!(shared.kind, Bridge);
    assert_eq!(shared.layer, 5);
    assert_eq!(shared.subtype, None);
    assert_eq!(
        Structure::shared([&bridge, &Structure::default()].into_iter()).kind,
        Ground
    );
    for (tag, kind) in [
        (("bridge", "no"), Tunnel),
        (("tunnel", "no"), Ground),
        (("cutting", "yes"), Ground),
        (("covered", "yes"), Covered),
        (("tunnel", "building_passage"), Tunnel),
    ] {
        let s = road(&[("layer", "-9"), tag]).structure;
        assert_eq!(s.kind, kind);
        assert_eq!(s.layer, -5);
    }
}

#[test]
fn surface_signals_and_crossings_only_mark_the_surface_road() {
    let sections = [
        road(&[("bridge", "yes")]),
        road(&[]),
        road(&[("tunnel", "yes")]),
    ];
    let line = east(100.);
    let signals =
        [Signal::read(frame().world([48., 0.]), &[("highway", "traffic_signals")]).unwrap()];
    let segments = [0, 1, 2].map(|i| RoadSegment {
        nodes: [i as i64, i as i64 + 3],
        line: &line,
        section: &sections[i],
        signals: &signals,
        crossings: &[],
    });
    let crossing = Crossing::read(
        1,
        &frame().line(&[[48., -10.], [48., 10.]]),
        &[("footway", "crossing")],
    )
    .unwrap();
    let network = render_network_with_crossings(&segments, &[crossing]);
    assert!(network.junctions.is_empty());
    assert_eq!(network.crossings.len(), 1);
    assert_eq!(network.crossings[0].structure.kind, StructureKind::Ground);
    for (i, street) in network.roads.into_iter().enumerate() {
        assert_eq!(
            street
                .unwrap()
                .markings
                .iter()
                .any(|m| m.0 == MarkingKind::Stop),
            i == 1
        );
    }
}

#[test]
fn separate_sidewalk_is_cut_at_the_curb_but_passes_under_a_bridge() {
    let sidewalk = CrossSection::read(&[("highway", "footway"), ("footway", "sidewalk")]).unwrap();
    let sections = [road(&[]), road(&[("bridge", "yes")]), sidewalk];
    let lines = [
        frame().line(&[[0., 0.], [60., 0.]]),
        frame().line(&[[0., 10.], [60., 10.]]),
        frame().line(&[[30., -20.], [30., 20.]]),
        frame().line(&[[10., 0.], [50., 0.]]),
        frame().line(&[[10., 3.], [50., 3.]]),
    ];
    let segments = [0, 1, 2, 3, 4].map(|i| RoadSegment {
        nodes: [i as i64, i as i64 + 5],
        line: &lines[i],
        section: &sections[i.min(2)],
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    let path = network.roads[2].as_ref().unwrap();
    assert_eq!(path.surface, path.parts[0]);
    assert_eq!(path.surface.len(), 2);
    // Two half caps of the 16-sided round ends, radius 1 m, stick out of the band.
    let cap = 8. * (PI / 8.).sin();
    close(polygons_area(&local(&path.surface)), 2. * (40. - 6.) + cap);
    assert_eq!(path.edges.len(), 4);
    assert!(network.roads[3].is_none());
    let parallel = network.roads[4].as_ref().unwrap();
    // At each end only the quarter of the round cap beyond the band and the curb is new.
    close(polygons_area(&local(&parallel.surface)), 40. + cap / 2.);
}

#[test]
fn junction_clips_an_independent_sidewalk_without_removing_the_crossing() {
    let street = road(&[]);
    let sidewalk = CrossSection::read(&[("highway", "footway"), ("footway", "sidewalk")]).unwrap();
    let lines = [[60., 0.], [-60., 0.], [0., 60.], [0., -60.], [1., 1.]]
        .map(|end| frame().line(&[[0., 0.], end]));
    let segments = [0, 1, 2, 3, 4].map(|i| RoadSegment {
        nodes: [if i == 4 { 2 } else { 1 }, i as i64 + 10],
        line: &lines[i],
        section: if i == 4 { &sidewalk } else { &street },
        signals: &[],
        crossings: &[],
    });
    let crossing = Crossing::read(
        1,
        &frame().line(&[[10., -9.], [10., 9.]]),
        &[("footway", "crossing")],
    )
    .unwrap();
    let network = render_network_with_crossings(&segments, &[crossing]);
    assert!(network.roads[4].is_none());
    assert_eq!(network.crossings.len(), 1);
    assert_eq!(network.junctions.len(), 1);
}

#[test]
fn walking_routes_have_unmarked_surfaces_with_mapped_or_default_widths() {
    use PartKind::{Footway, Path, Pedestrian, Steps};
    for (highway, kind, width) in [
        ("footway", Footway, 2.),
        ("pedestrian", Pedestrian, 5.),
        ("path", Path, 1.5),
        ("bridleway", Path, 1.5),
        ("steps", Steps, 2.),
    ] {
        let section = CrossSection::read(&[("highway", highway)]).unwrap();
        assert_eq!(section.parts[0].kind, kind);
        assert!(kind.is_pedestrian());
        let shapes = section.render(&east(20.), &Approaches::default()).unwrap();
        let unmarked = shapes.markings.iter().all(|m| m.0 == MarkingKind::Step);
        assert!(unmarked && shapes.arrows.is_empty());
        close(polygons_area(&local(&shapes.surface)), width * 20.);
    }
    let plaza = CrossSection::read(&[("highway", "pedestrian"), ("width", "8 m")]).unwrap();
    close(plaza.line_offset, 4.);
    let bike = CrossSection::read(&[("highway", "path"), ("bicycle", "designated")]).unwrap();
    assert!(matches!(bike.parts[0].kind, PartKind::CycleTrack(_)));
    assert_eq!(
        CrossSection::read(&[("highway", "footway"), ("footway", "crossing")])
            .unwrap()
            .parts[0]
            .kind,
        Footway
    );
}

#[test]
fn steps_have_evenly_spaced_treads_across_their_width() {
    let section = CrossSection::read(&[("highway", "steps"), ("width", "3")]).unwrap();
    let shapes = section.render(&east(10.), &Approaches::default()).unwrap();
    let f = frame();
    let treads: Vec<Vec<[f64; 2]>> = shapes
        .markings
        .iter()
        .filter(|m| m.0 == MarkingKind::Step)
        .map(|m| m.1.iter().map(|&p| f.local(p)).collect())
        .collect();
    assert_eq!(treads.len(), 26);
    for (i, t) in treads.iter().enumerate() {
        // Across an eastward line: constant x, 2.8 m long, 0.4 m apart.
        close(t[0][0], t[1][0]);
        close((t[0][1] - t[1][1]).abs(), 2.8);
        close(t[0][0], f64::from(i as u8) * 0.4);
    }
}

#[test]
fn walking_areas_require_polygon_tags_and_exclude_indoor_spaces() {
    let area = PartKind::pedestrian_area;
    let plaza = [("highway", "pedestrian"), ("area", "yes")];
    assert_eq!(area(&plaza), Some(PartKind::Pedestrian));
    assert!(CrossSection::read(&plaza).is_none());
    assert_eq!(
        area(&[("area:highway", "footway"), ("footway", "sidewalk")]),
        Some(PartKind::Sidewalk)
    );
    assert_eq!(
        area(&[("highway", "pedestrian"), ("type", "multipolygon")]),
        Some(PartKind::Pedestrian)
    );
    assert_eq!(area(&[("highway", "footway")]), None);
    assert_eq!(
        area(&[("area:highway", "pedestrian"), ("indoor", "yes")]),
        None
    );
    assert_eq!(area(&[("area:highway", "footway"), ("area", "no")]), None);
    assert_eq!(
        area(&[("area:highway", "footway"), ("footway", "crossing")]),
        None
    );
}

#[test]
fn footways_meeting_at_a_right_angle_leave_no_gap() {
    let footway = CrossSection::read(&[("highway", "footway")]).unwrap();
    let lines = [
        frame().line(&[[0., 0.], [20., 0.]]),
        frame().line(&[[20., 0.], [20., 20.]]),
    ];
    let segments = [0, 1].map(|i| RoadSegment {
        nodes: [-2 * i as i64 - 1, -2 * i as i64 - 2],
        line: &lines[i],
        section: &footway,
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    let corner = frame().world([20.6, -0.6]);
    let covered = network.roads.iter().flatten().any(|r| {
        r.surface.iter().any(|poly| {
            let ring = &poly[0];
            let mut inside = false;
            for (a, b) in ring.iter().zip(ring.iter().skip(1)) {
                if (a[1] > corner[1]) != (b[1] > corner[1])
                    && corner[0] < a[0] + (corner[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
                {
                    inside = !inside;
                }
            }
            inside
        })
    });
    assert!(covered, "the outside corner of the bend is a gap");
}

#[test]
fn width_lanes_sets_each_lane_in_osm_lane_order() {
    let travel = |tags: &[(&str, &str)]| {
        CrossSection::read(tags)
            .unwrap()
            .parts
            .iter()
            .filter(|p| p.kind.travel())
            .map(|p| p.width)
            .collect::<Vec<_>>()
    };
    // One-way: left to right in the direction of travel; an empty value keeps the default.
    assert_eq!(
        travel(&[
            ("highway", "primary"),
            ("oneway", "yes"),
            ("lanes", "3"),
            ("width:lanes", "3.75||2.75 m"),
        ]),
        [3.75, 3.5, 2.75]
    );
    // Two-way: backward lanes are listed from their own driver's left, so they come out
    // reversed in way order. A centre turn lane takes `width:lanes:both_ways`, and a whole
    // road `width` no longer rescales lanes that have their own widths.
    assert_eq!(
        travel(&[
            ("highway", "secondary"),
            ("lanes:backward", "2"),
            ("lanes:both_ways", "1"),
            ("lanes:forward", "1"),
            ("width:lanes:backward", "3.5|3"),
            ("width:lanes:both_ways", "2.5"),
            ("width:lanes:forward", "3.2"),
            ("width", "30"),
        ]),
        [3., 3.5, 2.5, 3.2]
    );
    // A plain `width:lanes` on a two-way road covers all lanes in way order.
    assert_eq!(
        travel(&[
            ("highway", "primary"),
            ("lanes", "2"),
            ("width:lanes", "3.75|")
        ]),
        [3.75, 3.5]
    );
}

#[test]
fn surface_is_read_and_a_junction_keeps_it_only_when_every_arm_agrees() {
    let sett = road(&[("surface", "sett")]).structure;
    assert_eq!(sett.surface.as_deref(), Some("sett"));
    let path = CrossSection::read(&[("highway", "footway"), ("surface", "gravel")]).unwrap();
    assert_eq!(path.structure.surface.as_deref(), Some("gravel"));
    let same = Structure::shared([&sett, &sett.clone()].into_iter());
    assert_eq!(same.surface.as_deref(), Some("sett"));
    let asphalt = road(&[("surface", "asphalt")]).structure;
    assert_eq!(
        Structure::shared([&sett, &asphalt].into_iter()).surface,
        None
    );
    assert_eq!(
        Structure::shared([&sett, &road(&[]).structure].into_iter()).surface,
        None
    );
}

#[test]
fn encoded_inputs_decode_to_the_same_values() {
    let section = CrossSection::read(&[
        ("highway", "primary"),
        ("lanes", "3"),
        ("turn:lanes:forward", "left|through"),
        ("bridge", "yes"),
        ("bridge:structure", "arch"),
        ("layer", "2"),
        ("surface", "sett"),
        ("sidewalk", "right"),
        ("parking:left", "lane"),
        ("parking:left:orientation", "diagonal"),
        ("cycleway:right", "lane"),
        ("busway:left", "lane"),
    ])
    .unwrap();
    let signal = Signal {
        structure: Structure::read(&[("tunnel", "yes")]),
        point: [0.1, 0.3],
        direction: Some(Direction::Backward),
    };
    let crossing = Crossing {
        way_id: 42,
        structure: Structure::default(),
        line: vec![[0.25, 0.5], [0.75, 1.0 / 3.0]],
        at: Some([0.5, 0.4]),
        mapped: true,
    };
    let mut buf = Vec::new();
    let mut e = Encoder(&mut buf);
    section.encode(&mut e);
    signal.encode(&mut e);
    crossing.encode(&mut e);
    let mut d = Decoder(&buf);
    assert_eq!(
        format!("{:?}", CrossSection::decode(&mut d)),
        format!("{section:?}")
    );
    assert_eq!(
        format!("{:?}", Signal::decode(&mut d)),
        format!("{signal:?}")
    );
    assert_eq!(
        format!("{:?}", Crossing::decode(&mut d)),
        format!("{crossing:?}")
    );
    assert_eq!(d.rest(), &[] as &[u8]);
}

#[test]
fn bridge_samples_follow_the_road_and_return_to_grade() {
    let line = east(100.);
    let section = road(&[("bridge", "yes"), ("width", "10")]);
    let road = RoadSegment {
        nodes: [1, 2],
        line: &line,
        section: &section,
        signals: &[],
        crossings: &[],
    };
    let mut a = BridgeNode::default();
    let mut b = BridgeNode::default();
    a.connect(2, &line, &section);
    b.connect(1, &line, &section);
    let heights = BridgeHeights::solve(&[(1, (a, true)), (2, (b, true))].into());
    let samples = heights.samples(&road, [0.; 2]);
    close(samples[0].height, 0.);
    close(samples.last().unwrap().height, 0.);
    let middle = &samples[samples.len() / 2];
    close(middle.height, 5.5);
    close(middle.bearing, 90.);
    close(middle.width, 10.);
    close(middle.depth, 1.4);
    for pair in samples.windows(2) {
        assert!(
            markings::distance(frame().local(pair[0].point), frame().local(pair[1].point)) < 5.001
        );
    }
}

#[test]
fn different_deck_levels_share_the_height_at_the_trimmed_cut() {
    let high = road(&[("bridge", "yes"), ("layer", "2")]);
    let low = road(&[("bridge", "yes"), ("layer", "1")]);
    let line = east(50.);
    let mut node = BridgeNode::default();
    node.connect(1, &line, &high);
    node.connect(3, &line, &low);
    let heights = BridgeHeights::solve(
        &[
            (1, (BridgeNode::default(), true)),
            (2, (node, false)),
            (3, (BridgeNode::default(), true)),
        ]
        .into(),
    );
    let samples = |nodes, section| {
        heights.samples(
            &RoadSegment {
                nodes,
                line: &line,
                section,
                signals: &[],
                crossings: &[],
            },
            [12., 12.],
        )
    };
    let first = samples([1, 2], &high);
    let second = samples([2, 3], &low);
    let end = first.last().unwrap();
    close(end.height, 5.5);
    close(end.height, second[0].height);
    close(frame().local(end.point)[0], 38.);
    close(frame().local(second[0].point)[0], 12.);
    close(first[0].height, 0.);
    close(second.last().unwrap().height, 0.);
}

#[test]
fn portal_faces_outward_and_preserves_sidewalks_and_lanes() {
    let approach = road(&[("sidewalk", "right"), ("lanes", "2"), ("oneway", "yes")]);
    let tunnel = road(&[("tunnel", "yes"), ("layer", "-1")]);
    let a = east(100.);
    let b = frame().line(&[[100., 0.], [130., 0.]]);
    let roads = [
        RoadSegment {
            nodes: [1, 2],
            line: &a,
            section: &approach,
            signals: &[],
            crossings: &[],
        },
        RoadSegment {
            nodes: [2, 3],
            line: &b,
            section: &tunnel,
            signals: &[],
            crossings: &[],
        },
    ];
    let portals = tunnel_portals(&roads, &render_network(&roads));
    assert_eq!(portals.len(), 1);
    let p = &portals[0];
    assert_eq!(p.node, 2);
    assert_eq!(p.layer, -1);
    assert_eq!(p.strips[0].0.kind, PartKind::Sidewalk);
    assert_eq!(p.strips[1].1, Some(MarkingKind::Lane));
    close(frame().local(p.points[0])[0], 100.);
    close(frame().local(*p.points.last().unwrap())[0], 40.);
    close(p.depth, 5.4);
}

#[test]
fn portal_approaches_stop_at_midpoint_and_skip_forks() {
    let roadway = road(&[]);
    let tunnel = road(&[("tunnel", "yes")]);
    let line = east(20.);
    let segment = |nodes, section| RoadSegment {
        nodes,
        section,
        line: &line,
        signals: &[],
        crossings: &[],
    };
    let passage = road(&[("tunnel", "building_passage"), ("layer", "-1")]);
    let building = [segment([1, 2], &passage), segment([2, 3], &roadway)];
    assert!(tunnel_portals(&building, &render_network(&building)).is_empty());
    let mut roads = vec![
        segment([1, 2], &tunnel),
        segment([2, 3], &roadway),
        segment([3, 4], &tunnel),
    ];
    let portals = tunnel_portals(&roads, &render_network(&roads));
    assert_eq!(portals.len(), 2);
    for p in portals {
        close(p.run, 10.);
        close(p.depth, 1.8);
    }
    roads.push(segment([2, 5], &roadway));
    roads.push(segment([3, 6], &tunnel));
    assert!(tunnel_portals(&roads, &render_network(&roads)).is_empty());
}

#[test]
fn subway_entrance_stays_at_the_tagged_tunnel_and_stops_before_the_road() {
    // Grozăvești has an open path with layer=-1 between the entrance and crossing.
    let bore = road(&[("highway", "footway"), ("tunnel", "yes"), ("layer", "-1")]);
    let approach = road(&[("highway", "footway"), ("layer", "-1")]);
    assert_eq!(approach.structure.kind, StructureKind::Ground);
    assert_eq!(approach.structure.layer, -1);
    let street = road(&[("width", "8"), ("lanes", "2")]);
    let tunnel = frame().line(&[[-20., 0.], [0., 0.]]);
    let path = east(30.);
    let across = frame().line(&[[16., -12.], [16., 12.]]);
    let segment = |nodes, section, line| RoadSegment {
        nodes,
        section,
        line,
        signals: &[],
        crossings: &[],
    };
    let segments = [
        segment([-1, -2], &bore, &tunnel),
        segment([-2, -3], &approach, &path),
        segment([4, 5], &street, &across),
    ];
    let network = render_network(&segments);
    let portals = tunnel_portals(&segments, &network);
    assert_eq!(portals.len(), 1);
    let portal = &portals[0];
    assert_eq!(portal.node, -2);
    close(frame().local(portal.points[0])[0], 0.);
    assert!(portal.run > 10. && portal.run < 12., "{}", portal.run);

    // A two-metre cycle track along the near kerb takes priority over the ramp.
    let cycle = road(&[("highway", "cycleway"), ("width", "2")]);
    let track = frame().line(&[[11., -12.], [11., 12.]]);
    let mut segments = Vec::from(segments);
    segments.push(segment([-6, -7], &cycle, &track));
    let portals = tunnel_portals(&segments, &render_network(&segments));
    assert_eq!(portals.len(), 1);
    close(portals[0].run, 9.);
}

#[test]
fn cycle_strips_cross_junctions_on_the_same_side_only() {
    let west = frame().line(&[[-50., 0.], [0., 0.]]);
    let east = east(50.);
    let north = frame().line(&[[0., 0.], [0., 50.]]);
    let south = frame().line(&[[0., 0.], [0., -50.]]);
    let track = road(&[("cycleway:right", "track")]);
    let lane = road(&[("cycleway:right", "lane")]);
    let plain = road(&[]);
    let junction_with = |other: &CrossSection| {
        junction(&[
            Arm {
                line: &west,
                section: &track,
                at_start: false,
                beyond: None,
            },
            Arm {
                line: &east,
                section: other,
                at_start: true,
                beyond: None,
            },
            Arm {
                line: &north,
                section: &plain,
                at_start: true,
                beyond: None,
            },
            Arm {
                line: &south,
                section: &plain,
                at_start: true,
                beyond: None,
            },
        ])
        .unwrap()
    };
    let j = junction_with(&lane);
    assert_eq!(j.strips.len(), 1);
    assert_eq!(j.markings.len(), 2);
    for (kind, line) in &j.markings {
        assert_eq!(*kind, MarkingKind::CycleCrossing);
        let first = frame().local(line[0])[0];
        let last = frame().local(*line.last().unwrap())[0];
        close(first.min(last), -j.trims[0]);
        close(first.max(last), j.trims[1]);
        assert!(line.iter().all(|&p| frame().local(p)[1] < 0.));
    }
    for other in [
        plain.clone(),
        road(&[("cycleway:left", "lane")]),
        road(&[("cycleway:right", "opposite_lane")]),
        road(&[("cycleway:right", "track"), ("bridge", "yes")]),
    ] {
        assert_eq!(junction_with(&other).strips.len(), 0);
    }
}

#[test]
fn bus_lanes_carry_straight_through_junctions_but_not_round_corners() {
    let west = frame().line(&[[-50., 0.], [0., 0.]]);
    let east = east(50.);
    let north = frame().line(&[[0., 0.], [0., 50.]]);
    let south = frame().line(&[[0., 0.], [0., -50.]]);
    let bus = road(&[
        ("oneway", "yes"),
        ("lanes", "2"),
        ("bus:lanes", "|designated"),
    ]);
    let plain = road(&[]);
    let junction_with = |ahead: &CrossSection, side: &CrossSection| {
        junction(&[
            Arm {
                line: &west,
                section: &bus,
                at_start: false,
                beyond: None,
            },
            Arm {
                line: &east,
                section: ahead,
                at_start: true,
                beyond: None,
            },
            Arm {
                line: &north,
                section: side,
                at_start: true,
                beyond: None,
            },
            Arm {
                line: &south,
                section: &plain,
                at_start: true,
                beyond: None,
            },
        ])
        .unwrap()
    };
    let j = junction_with(&bus, &plain);
    assert_eq!(j.strips.len(), 1);
    assert!(matches!(j.strips[0].0, PartKind::Bus(_)));
    // No cycle crossing edges for a bus lane.
    assert!(
        j.markings
            .iter()
            .all(|(k, _)| *k != MarkingKind::CycleCrossing)
    );
    // On the right of travel, from one trimmed end to the other.
    let points: Vec<[f64; 2]> = local(&j.strips[0].1)
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    assert!(points.iter().all(|p| p[1] < 0.01));
    assert!(points.iter().any(|p| p[1] < -2.));
    let xs = points.iter().map(|p| p[0]);
    close(xs.clone().fold(f64::INFINITY, f64::min), -j.trims[0]);
    close(xs.fold(f64::NEG_INFINITY, f64::max), j.trims[1]);
    // A bus lane on a side road does not join round the corner, and a cycle lane ahead
    // does not continue a bus lane.
    let side = road(&[
        ("oneway", "-1"),
        ("lanes", "2"),
        ("bus:lanes", "designated|"),
    ]);
    assert_eq!(junction_with(&plain, &side).strips.len(), 0);
    assert_eq!(
        junction_with(&road(&[("cycleway:right", "lane")]), &plain)
            .strips
            .len(),
        0
    );
}

#[test]
fn mapped_cycle_crossings_respect_unmarked_tags() {
    for (tag, count) in [
        (("crossing", "marked"), 2),
        (("crossing", "unmarked"), 0),
        (("crossing:markings", "no"), 0),
    ] {
        let section = road(&[("highway", "cycleway"), ("cycleway", "crossing"), tag]);
        let shapes = section.render(&east(12.), &Approaches::default()).unwrap();
        assert_eq!(shapes.markings.len(), count);
        assert!(
            shapes
                .markings
                .iter()
                .all(|(k, _)| *k == MarkingKind::CycleCrossing)
        );
    }
}

#[test]
fn shared_paths_split_the_mapped_width_and_stop_at_curbs() {
    for tags in [
        [("highway", "footway"), ("bicycle", "designated")],
        [("highway", "cycleway"), ("foot", "yes")],
        [("highway", "pedestrian"), ("bicycle", "yes")],
    ] {
        let path = CrossSection::read(&tags).unwrap();
        assert!(path.is_path() && path.walking_path());
        assert_eq!(path.parts.len(), 2);
        assert!(matches!(path.parts[1].kind, PartKind::CycleTrack(_)));
        for p in &path.parts {
            close(p.width, 1.5);
        }
    }
    let path = CrossSection::read(&[
        ("highway", "path"),
        ("bicycle", "designated"),
        ("foot", "designated"),
        ("segregated", "no"),
        ("width", "4"),
    ])
    .unwrap();
    close(path.line_offset, 2.);
    let sections = [road(&[]), path];
    let lines = [east(60.), frame().line(&[[30., -20.], [30., 20.]])];
    let segments = [0, 1].map(|i| RoadSegment {
        nodes: [i as i64, i as i64 + 2],
        line: &lines[i],
        section: &sections[i],
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    let shapes = network.roads[1].as_ref().unwrap();
    assert_eq!(shapes.parts.len(), 2);
    for strip in &shapes.parts {
        assert_eq!(strip.len(), 2);
        close(polygons_area(&local(strip)), 2. * (40. - 6.));
    }
}

#[test]
fn exclusive_paths_and_mapped_crossings_remain_single_strips() {
    for tags in [
        [("highway", "cycleway"), ("foot", "no")],
        [("highway", "footway"), ("bicycle", "dismount")],
        [("highway", "path"), ("bicycle", "designated")],
    ] {
        assert_eq!(CrossSection::read(&tags).unwrap().parts.len(), 1);
    }
    let crossing = CrossSection::read(&[
        ("highway", "cycleway"),
        ("cycleway", "crossing"),
        ("foot", "yes"),
    ])
    .unwrap();
    assert_eq!(crossing.parts.len(), 1);
    assert!(crossing.marked);
}

#[test]
fn arad_level_underpass_uses_both_decks_without_flattening_other_tunnels() {
    let path = east(22.);
    let decks = [6., 16.].map(|x| frame().line(&[[x, -15.], [x, 15.]]));
    let bridge = road(&[("bridge", "yes"), ("layer", "1"), ("lanes", "3")]);
    let nearby = || decks.iter().map(|line| (line.as_slice(), &bridge));
    for tags in [
        vec![("tunnel", "yes")],
        vec![("tunnel", "yes"), ("layer", "0")],
    ] {
        let tunnel = road(&tags);
        assert!(tunnel.is_level_underpass(&path, nearby()));
        assert!(!tunnel.is_level_underpass(&path, nearby().take(1)));
        assert!(!tunnel.is_level_underpass(&east(75.), nearby()));
        assert!(!tunnel.is_level_underpass(&path, std::iter::empty()));
    }
    let below = road(&[("tunnel", "yes"), ("layer", "-1")]);
    assert!(!below.is_level_underpass(&path, nearby()));
    let passage = road(&[("tunnel", "building_passage")]);
    assert!(!passage.is_level_underpass(&path, nearby()));
    let parallel = frame().line(&[[0., 1.], [22., 1.]]);
    let tunnel = road(&[("tunnel", "yes")]);
    assert!(!tunnel.is_level_underpass(&path, [(parallel.as_slice(), &bridge)].into_iter()));
}

#[test]
fn parking_rounds_both_windings_and_keeps_islands() {
    let mut lot = frame().line(&[[0., 0.], [20., 0.], [20., 10.], [0., 10.], [0., 0.]]);
    let island = frame().line(&[[8., 4.], [12., 4.], [12., 6.], [8., 6.]]);
    for _ in 0..2 {
        let polygons = round_parking_lot(vec![lot.clone(), island.clone()]);
        let shapes = local(&polygons);
        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 2);
        assert_eq!(shapes[0][0].len(), 20);
        assert!((188. ..192.).contains(&polygons_area(&shapes)));
        for &[x, y] in &shapes[0][0] {
            assert!(x.min(20. - x) + y.min(10. - y) > 0.99);
        }
        lot.reverse();
    }
}

#[test]
fn narrow_parking_lots_survive_rounding() {
    let lot = frame().line(&[[0., 0.], [10., 0.], [10., 1.], [0., 1.]]);
    let shapes = local(&round_parking_lot(vec![lot]));
    assert!((9. ..10.).contains(&polygons_area(&shapes)));
}

#[test]
fn arad_fork_connects_the_only_cycle_lane_even_when_car_lane_counts_differ() {
    let bike = road(&[
        ("oneway", "yes"),
        ("lanes", "2"),
        ("cycleway:right", "lane"),
    ]);
    let plain = road(&[("oneway", "yes"), ("lanes", "2")]);
    let lines = [
        frame().line(&[[-80., 0.], [0., 0.]]),
        east(80.),
        frame().line(&[[0., 0.], [80., -20.]]),
    ];
    let build_fork = |branch: &CrossSection| {
        let sections = [&bike, &bike, branch];
        let arms = [0, 1, 2].map(|i| Arm {
            line: &lines[i],
            section: sections[i],
            at_start: i != 0,
            beyond: None,
        });
        junction(&arms).unwrap()
    };
    let j = build_fork(&plain);
    assert_eq!(j.strips.len(), 1);
    let edges = j
        .markings
        .iter()
        .filter(|m| m.0 == MarkingKind::CycleCrossing)
        .collect::<Vec<_>>();
    assert_eq!(edges.len(), 2);
    for (_, edge) in edges {
        let x = frame().local(edge[0])[0];
        let y = frame().local(*edge.last().unwrap())[0];
        close(x.min(y), -j.trims[0]);
        close(x.max(y), j.trims[1]);
        assert!(edge.iter().all(|&p| frame().local(p)[1] < 0.));
    }
    // With a cycle lane on both branches, both merge into the one on the trunk.
    assert_eq!(build_fork(&bike).strips.len(), 2);
}

#[test]
fn unmarked_roads_have_no_dividers_on_surface_or_portal() {
    for value in ["yes", "no"] {
        let surface = road(&[("lanes", "4"), ("lane_markings", value)]);
        let tunnel = road(&[("tunnel", "yes"), ("layer", "-1")]);
        let lines = [east(80.), frame().line(&[[80., 0.], [110., 0.]])];
        let sections = [&surface, &tunnel];
        let roads = [0, 1].map(|i| RoadSegment {
            nodes: [i as i64, i as i64 + 1],
            line: &lines[i],
            section: sections[i],
            signals: &[],
            crossings: &[],
        });
        let network = render_network(&roads);
        let count = if value == "yes" { 3 } else { 0 };
        assert_eq!(network.roads[0].as_ref().unwrap().markings.len(), count);
        let portals = tunnel_portals(&roads, &network);
        assert_eq!(portals.len(), 1);
        assert_eq!(
            portals[0]
                .strips
                .iter()
                .filter(|(_, m)| m.is_some())
                .count(),
            count
        );
    }
}

#[test]
fn cycle_lanes_go_straight_on_and_round_the_curb_they_share() {
    let bike = road(&[("cycleway:right", "lane")]);
    let plain = road(&[]);
    let lines = [
        frame().line(&[[-40., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [0., -40.]]),
        east(40.),
        frame().line(&[[0., 0.], [-30., -30.]]),
    ];
    let arm = |i: usize, section| Arm {
        line: &lines[i],
        section,
        at_start: i != 0,
        beyond: None,
    };
    let mut arms = vec![arm(0, &bike), arm(1, &bike), arm(2, &plain)];
    let turn = junction(&arms).unwrap();
    assert_eq!(turn.strips.len(), 1);
    assert_eq!(turn.markings.len(), 2);
    assert!(turn.markings.iter().flat_map(|(_, edge)| edge).all(|&p| {
        let [x, y] = frame().local(p);
        x < 0. && y < 0.
    }));
    arms.push(arm(3, &plain));
    assert_eq!(junction(&arms).unwrap().strips.len(), 0);
    arms.pop();
    arms[2] = arm(2, &bike);
    let straight = junction(&arms).unwrap();
    assert_eq!(straight.strips.len(), 2);
    let reaches = |f: fn([f64; 2]) -> bool| {
        straight
            .strips
            .iter()
            .filter(|(_, area)| local(area).iter().flatten().flatten().any(|&p| f(p)))
            .count()
    };
    assert_eq!(reaches(|[x, _]| x > 1.), 1);
    assert_eq!(reaches(|[_, y]| y < -5.), 1);
}

fn segment<'a>(nodes: [i64; 2], line: &'a Ring, section: &'a CrossSection) -> RoadSegment<'a> {
    RoadSegment {
        nodes,
        line,
        section,
        signals: &[],
        crossings: &[],
    }
}

/// A main road along the x axis with a side street going north from its middle.
fn side_street(lean: f64) -> ([Ring; 3], [CrossSection; 2]) {
    (
        [
            frame().line(&[[-60., 0.], [0., 0.]]),
            frame().line(&[[0., 0.], [60., 0.]]),
            frame().line(&[[0., 0.], [lean, 60.]]),
        ],
        [
            road(&[("highway", "primary"), ("lanes", "4")]),
            road(&[("lanes", "2")]),
        ],
    )
}

fn node_crossing(at: [f64; 2], path: [[f64; 2]; 2], mapped: bool) -> Crossing {
    Crossing {
        way_id: 1,
        structure: Structure::default(),
        line: frame().line(&path),
        at: Some(frame().world(at)),
        mapped,
    }
}

#[test]
fn crossing_on_a_side_street_moves_clear_of_the_main_road() {
    let (lines, [main, side]) = side_street(0.);
    let segments = [
        segment([1, 2], &lines[0], &main),
        segment([2, 3], &lines[1], &main),
        segment([2, 4], &lines[2], &side),
    ];
    // Mapped 3 m from the centre line of a road that reaches at least 6 m out.
    let crossing = node_crossing([0., 3.], [[-15., 3.], [15., 3.]], true);
    let result = render_network_with_crossings(&segments, &[crossing]);
    let curb = main.parts.iter().map(|p| p.width).sum::<f64>() / 2.;
    let paint = local(&result.crossings[0].polygons);
    assert!(paint.len() >= 5);
    for &[x, y] in paint.iter().flatten().flatten() {
        assert!(y > curb, "{y} is in the main road");
        // The corners widen the street, but the crossing stays between them.
        assert!(x.abs() < 3. + 4.);
    }
}

#[test]
fn crossing_bars_lie_along_the_road_even_when_the_path_is_oblique() {
    let line = frame().line(&[[-50., 0.], [50., 0.]]);
    let section = road(&[("lanes", "2")]);
    let segments = [segment([1, 2], &line, &section)];
    let bars = |mapped, path| {
        let result =
            render_network_with_crossings(&segments, &[node_crossing([0., 0.], path, mapped)]);
        local(&result.crossings[0].polygons)
    };
    let slanted = [[-8., -14.], [8., 14.]];
    let oblique = bars(true, slanted);
    assert!(oblique.len() >= 5);
    for bar in &oblique {
        // Each bar has two long sides along the road.
        let ring = &bar[0];
        let along = ring
            .iter()
            .zip(ring.iter().cycle().skip(1))
            .filter(|(a, b)| (a[1] - b[1]).abs() < 0.01 && (a[0] - b[0]).abs() > 2.)
            .count();
        assert_eq!(along, 2);
    }
    let spread = |bars: &[Polygon]| {
        let x = bars.iter().flatten().flatten().map(|p| p[0]);
        x.clone().fold(f64::MIN, f64::max) - x.fold(f64::MAX, f64::min)
    };
    // The mapped path sets the slant. A guess, or a path along the road, goes square across.
    assert!(spread(&oblique) > 4.);
    assert!(spread(&bars(false, slanted)) < 3.1);
    assert!(spread(&bars(true, [[-15., -1.], [15., 1.]])) < 3.1);
}

#[test]
fn lane_lines_stop_at_the_stripes() {
    let line = frame().line(&[[-50., 0.], [50., 0.]]);
    let section = road(&[("lanes", "2")]);
    let crossing = node_crossing([0., 0.], [[0., -10.], [0., 10.]], true);
    let result = render_network_with_crossings(&[segment([1, 2], &line, &section)], &[crossing]);
    let markings = &result.roads[0].as_ref().unwrap().markings;
    let center = markings.iter().filter(|m| m.0 == MarkingKind::Center);
    assert_eq!(center.clone().count(), 2);
    for &p in center.flat_map(|m| &m.1) {
        assert!(frame().local(p)[0].abs() > 1.79);
    }
}

#[test]
fn corner_reaches_past_a_short_segment() {
    // The side street's first piece is only 6 m long, as where a crossing splits it.
    let (lines, [main, side]) = side_street(0.);
    let short = frame().line(&[[0., 0.], [0., 9.]]);
    let rest = frame().line(&[[0., 9.], [0., 60.]]);
    let whole = render_network(&[
        segment([1, 2], &lines[0], &main),
        segment([2, 3], &lines[1], &main),
        segment([2, 4], &lines[2], &side),
    ]);
    let split = render_network(&[
        segment([1, 2], &lines[0], &main),
        segment([2, 3], &lines[1], &main),
        segment([2, 5], &short, &side),
        segment([5, 4], &rest, &side),
    ]);
    let area = |n: &Network| {
        let asphalt = n
            .junctions
            .values()
            .map(|j| &j.carriageway)
            .chain(n.roads.iter().flatten().map(|r| &r.surface))
            .flat_map(|a| local(a))
            .collect::<Vec<_>>();
        polygons_area(&asphalt.simplify_shape(FillRule::NonZero))
    };
    assert!((area(&whole) - area(&split)).abs() < 0.5);
}

#[test]
fn sidewalk_corners_stay_beside_the_road() {
    // A sidewalk on one road only: its corner ends in a thin wedge, which must not grow
    // needles across the asphalt.
    let (lines, [main, _]) = side_street(25.);
    let paved = road(&[("lanes", "2"), ("sidewalk", "both")]);
    let network = render_network(&[
        segment([1, 2], &lines[0], &main),
        segment([2, 3], &lines[1], &main),
        segment([2, 4], &lines[2], &paved),
    ]);
    let j = &network.junctions[&2];
    let (asphalt, sidewalk) = (local(&j.carriageway), local(&j.sidewalk));
    assert!(polygons_area(&sidewalk) > 1.);
    let both = asphalt.iter().chain(&sidewalk).cloned().collect::<Vec<_>>();
    let union = polygons_area(&both.simplify_shape(FillRule::NonZero));
    let sum = polygons_area(&asphalt) + polygons_area(&sidewalk);
    assert!((sum - union).abs() < 0.01, "{sum} {union}");
}

#[test]
fn turn_pocket_opens_beside_the_through_lane() {
    let narrow = road(&[("lanes", "1"), ("oneway", "yes")]);
    let wide = road(&[
        ("lanes", "2"),
        ("oneway", "yes"),
        ("turn:lanes", "through|right"),
    ]);
    let before = frame().line(&[[-50., 0.], [0., 0.]]);
    let after = east(50.);
    let shifts = pocket_shifts(&[(1, &before, &narrow, 1), (2, &after, &wide, 0)]);
    let [(2, shift)] = shifts[..] else {
        panic!("{shifts:?}");
    };
    // The through lane ends up centred on the line, like the single lane before it.
    let mut moved = wide.clone();
    moved.shift(shift);
    close(moved.line_offset - moved.parts[0].width / 2., 0.);
    // Drawn against the way, the pocket is on the other side.
    let back = road(&[
        ("lanes", "2"),
        ("oneway", "-1"),
        ("turn:lanes", "through|right"),
    ]);
    let single = road(&[("lanes", "1"), ("oneway", "-1")]);
    let shifts = pocket_shifts(&[(1, &before, &single, 1), (2, &after, &back, 0)]);
    assert_eq!(shifts, [(2, -shift)]);
    // A neighbour with just as many lanes keeps the road where it is.
    let equal = road(&[("lanes", "2"), ("oneway", "yes")]);
    assert_eq!(
        pocket_shifts(&[(1, &before, &equal, 1), (2, &after, &wide, 0)]),
        [(2, 0.)]
    );
    // So does an explicit placement.
    let placed = road(&[
        ("lanes", "2"),
        ("oneway", "yes"),
        ("turn:lanes", "through|right"),
        ("placement", "right_of:1"),
    ]);
    assert!(!placed.has_pockets());
}

#[test]
fn motorway_exit_and_entry_get_an_extra_lane() {
    let motorway = road(&[("highway", "motorway"), ("oneway", "yes"), ("lanes", "2")]);
    let link = road(&[
        ("highway", "motorway_link"),
        ("oneway", "yes"),
        ("lanes", "1"),
    ]);
    let travel = |r: &Road| r.section.parts.iter().filter(|p| p.kind.travel()).count();
    let build = |ramp: Ring, nodes| {
        let piece = |nodes, line, section: &CrossSection| Road {
            source: 0,
            nodes,
            line,
            section: section.clone(),
        };
        let mut roads = vec![
            piece([1, 2], frame().line(&[[-600., 0.], [0., 0.]]), &motorway),
            piece([2, 3], east(600.), &motorway),
            piece(nodes, ramp, &link),
        ];
        add_slip_lanes(&mut roads);
        roads
    };
    // Length of the wide stretches before and after the node.
    let wide = |roads: &[Road]| {
        let mut lengths = [0.; 2];
        for r in roads.iter().filter(|r| travel(r) == 3) {
            let line = r.line.iter().map(|&p| frame().local(p)).collect::<Ring>();
            lengths[usize::from(line[1][0] > 1.)] += line_length(&line);
        }
        lengths
    };
    let exit = build(
        frame().line(&[[0., 0.], [100., -20.], [200., -60.]]),
        [2, 4],
    );
    let [before, after] = wide(&exit);
    assert!((before - 150.).abs() < 0.1, "{before}");
    // Past the node the lane lasts until the slip road is clear of the motorway.
    assert!((20. ..80.).contains(&after), "{after}");
    let entry = build(
        frame().line(&[[-200., -60.], [-100., -20.], [0., 0.]]),
        [4, 2],
    );
    let [before, after] = wide(&entry);
    assert!((after - 150.).abs() < 0.1, "{after}");
    assert!((20. ..80.).contains(&before), "{before}");
    // The new lane is on the right. The others stay where they are.
    for r in exit.iter().chain(&entry).filter(|r| travel(r) == 3) {
        close(r.section.line_offset, motorway.line_offset);
    }
    // The additional ramp lane must never pull the original lane divider
    // off the motorway axis, including inside the join itself.
    for roads in [&exit, &entry] {
        let segments = roads
            .iter()
            .map(|r| segment(r.nodes, &r.line, &r.section))
            .collect::<Vec<_>>();
        let rendered = render_network(&segments);
        let join = &rendered.junctions[&2];
        assert_eq!(join.carriageway.len(), 1);
        assert!(
            join.markings
                .iter()
                .any(|(kind, line)| *kind == MarkingKind::Lane
                    && line.iter().all(|&p| frame().local(p)[1].abs() < 0.01))
        );
    }
    // The pieces still join up from node 1 to node 3.
    let mut at = 1;
    let mut seen = 0;
    while let Some(next) = exit
        .iter()
        .find(|r| r.nodes[0] == at && r.section.class == RoadClass::Fast)
    {
        at = next.nodes[1];
        seen += 1;
    }
    assert_eq!((at, seen), (3, 4));
}

#[test]
fn arrows_stand_clear_of_stop_bars_and_stripes() {
    let section = road(&[
        ("lanes", "2"),
        ("oneway", "yes"),
        ("turn:lanes", "left|through"),
    ]);
    let signals = [Signal {
        structure: Structure::default(),
        point: frame().world([56., 0.]),
        direction: None,
    }];
    let crossings = [frame().line(&[[54., -9.], [54., 9.]])];
    let shapes = section
        .render(
            &east(60.),
            &Approaches {
                arms: [2, 3],
                signals: &signals,
                crossings: &crossings,
                ..Approaches::default()
            },
        )
        .unwrap();
    let stop = shapes
        .markings
        .iter()
        .find(|m| m.0 == MarkingKind::Stop)
        .map(|m| frame().local(m.1[0])[0])
        .unwrap();
    assert!(shapes.arrows.len() >= 2);
    for arrow in &shapes.arrows {
        let tip = frame().local(arrow.point)[0] + 2.5;
        assert!(tip < stop - 0.5, "{tip} {stop}");
    }
    // Even a short piece in front of a junction shows its turns.
    let ctx = Approaches {
        arms: [2, 3],
        ..Approaches::default()
    };
    assert_eq!(section.render(&east(8.), &ctx).unwrap().arrows.len(), 2);
}

#[test]
fn oituz_divider_stays_on_the_way_across_both_parts_of_the_turn_pocket() {
    let narrow = road(&[("highway", "primary"), ("lanes", "4")]);
    let wide = road(&[
        ("highway", "primary"),
        ("lanes", "5"),
        ("lanes:forward", "3"),
        ("lanes:backward", "2"),
        ("turn:lanes:forward", "through|through;right|right"),
    ]);
    let reversed = road(&[
        ("highway", "primary"),
        ("lanes", "5"),
        ("lanes:backward", "3"),
        ("lanes:forward", "2"),
        ("turn:lanes:backward", "through|through;right|right"),
    ]);
    let left = frame().line(&[[-30., 0.], [0., 0.]]);
    let right = east(20.);
    let back = frame().line(&[[20., 0.], [0., 0.]]);
    let start = [(1, left.as_slice(), &narrow, 1), (2, &right, &wide, 0)];
    let middle = [(2, left.as_slice(), &wide, 1), (3, &right, &wide, 0)];
    let end = [(3, left.as_slice(), &wide, 1), (4, &back, &reversed, 1)];
    for nodes in [[start, middle, end], [end, middle, start]] {
        let mut shifts = PocketShifts::default();
        for arms in nodes {
            shifts.observe(&arms);
        }
        let shifts = shifts.resolve();
        assert_eq!(shifts[&2], -1.75);
        assert_eq!(shifts[&3], -1.75);
        assert_eq!(shifts[&4], 1.75);
        let mut moved = wide.clone();
        moved.shift(shifts[&2]);
        let result = junction(&[
            Arm {
                line: &left,
                section: &narrow,
                at_start: false,
                beyond: None,
            },
            Arm {
                line: &right,
                section: &moved,
                at_start: true,
                beyond: None,
            },
        ])
        .unwrap();
        let center = result
            .markings
            .iter()
            .find(|m| m.0 == MarkingKind::Center)
            .unwrap();
        assert!(center.1.iter().all(|&p| frame().local(p)[1].abs() < 0.001));
    }
    // A real tag change inside the pocket must not introduce another taper.
    let mut shifted = wide.clone();
    shifted.shift(-1.75);
    let far = frame().line(&[[20., 0.], [48., 0.]]);
    let network = render_network(&[
        segment([1, 2], &left, &narrow),
        segment([2, 3], &right, &shifted),
        segment([3, 4], &far, &shifted),
    ]);
    assert!(!network.junctions.contains_key(&3));
    for road in network.roads.iter().flatten() {
        let (_, center) = road
            .markings
            .iter()
            .find(|m| m.0 == MarkingKind::Center)
            .unwrap();
        assert!(center.iter().all(|&p| frame().local(p)[1].abs() < 0.001));
    }
    let mut placed = wide.clone();
    placed.placed = true;
    let mut shifts = PocketShifts::default();
    shifts.observe(&start);
    shifts.observe(&middle);
    shifts.observe(&[(3, &left, &wide, 1), (4, &right, &placed, 0)]);
    assert!(shifts.resolve().is_empty());
}

#[test]
fn marasti_keeps_four_lanes_abreast_at_the_start_of_the_median() {
    let main = road(&[("highway", "secondary"), ("lanes", "4")]);
    let branch = road(&[("highway", "secondary"), ("lanes", "2"), ("oneway", "yes")]);
    // The undivided road has only 6.3 m back to the bus access.
    let lines = [
        frame().line(&[[0., 0.], [-6.3, 0.]]),
        frame().line(&[[0., 0.], [9., -3.], [16., -6.], [21., -9.]]),
        frame().line(&[[21., 9.], [16., 6.], [9., 3.], [0., 0.]]),
    ];
    let segments = [0, 1, 2].map(|i| RoadSegment {
        nodes: [[1, 2], [1, 3], [4, 1]][i],
        line: &lines[i],
        section: if i == 0 { &main } else { &branch },
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    let joined = &network.junctions[&1];
    let divider = joined
        .markings
        .iter()
        .find(|m| m.0 == MarkingKind::Center)
        .unwrap();
    assert!(frame().local(*divider.1.last().unwrap())[0] > 3.);
    let lanes = joined
        .markings
        .iter()
        .filter(|m| m.0 == MarkingKind::Lane)
        .collect::<Vec<_>>();
    assert_eq!(lanes.len(), 2);
    for (_, line) in lanes {
        for &p in line {
            let [x, y] = frame().local(p);
            if x < 5. {
                assert!((y.abs() - 3.25).abs() < 0.2, "{x} {y}");
            }
        }
    }
    // The full 13 m of asphalt should survive on both sides of the cut.
    let asphalt = local(&joined.carriageway);
    for x in [-2., 0., 3.] {
        for y in [-6.4, 6.4] {
            assert!(
                asphalt
                    .iter()
                    .any(|p| rustile_geom::point_in_ring([x, y], &p[0]))
            );
        }
    }
    let mut fork = segments;
    fork[2].nodes = [1, 4];
    let other = frame().line(&[[0., 0.], [21., 9.]]);
    fork[2].line = &other;
    let ends = std::collections::BTreeMap::from([(1, vec![(0, 0), (1, 0), (2, 0)])]);
    assert!(divided::align(&fork, &ends).0.is_empty());
}

#[test]
fn merge_supplies_the_turn_lanes_on_a_one_way_road() {
    let two = road(&[("oneway", "yes"), ("lanes", "2")]);
    let three = road(&[("oneway", "yes"), ("lanes", "3")]);
    let five = road(&[
        ("oneway", "yes"),
        ("lanes", "5"),
        ("turn:lanes", "left|through|right|right|right"),
    ]);
    let a = frame().line(&[[-20., 0.], [0., 0.]]);
    let b = frame().line(&[[-20., 6.], [0., 0.]]);
    let c = east(13.);
    let mut shifts = PocketShifts::default();
    shifts.observe(&[(1, &a, &two, 1), (2, &b, &three, 1), (3, &c, &five, 0)]);
    shifts.observe(&[(3, &a, &five, 1), (4, &c, &two, 0)]);
    assert!(shifts.resolve().is_empty());
    // Bucharest way 23580658: a one-lane service road joins where the turn lane opens.
    let side = road(&[("highway", "service"), ("oneway", "yes")]);
    let pocket = road(&[
        ("oneway", "yes"),
        ("lanes", "3"),
        ("turn:lanes", "through|through|right"),
    ]);
    let mut shifts = PocketShifts::default();
    shifts.observe(&[(1, &a, &two, 1), (2, &b, &side, 1), (3, &c, &pocket, 0)]);
    assert_eq!(shifts.resolve()[&3], -1.5);
}

#[test]
fn divided_road_can_continue_past_a_tag_change_and_rejoin_at_the_far_end() {
    let main = road(&[("lanes", "4")]);
    let branch = road(&[("lanes", "2"), ("oneway", "yes")]);
    let lines = [
        frame().line(&[[-50., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [3., -1.]]),
        frame().line(&[[3., -1.], [15., -5.], [90., -5.], [105., 0.]]),
        frame().line(&[[105., 0.], [90., 5.], [15., 5.], [0., 0.]]),
        frame().line(&[[105., 0.], [155., 0.]]),
    ];
    let segments = [0, 1, 2, 3, 4].map(|i| RoadSegment {
        nodes: [[1, 2], [2, 3], [3, 4], [4, 2], [4, 5]][i],
        line: &lines[i],
        section: if i == 0 || i == 4 { &main } else { &branch },
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    // A real four-metre median remains between the six-metre carriageways.
    let paved = |p| {
        network
            .roads
            .iter()
            .flatten()
            .flat_map(|r| &r.surface)
            .any(|poly| rustile_geom::point_in_ring(frame().world(p), &poly[0]))
    };
    for x in [30., 55., 80.] {
        for y in [-7.9, -2.1, 2.1, 7.9] {
            assert!(paved([x, y]));
        }
        for y in [-1.9, 0., 1.9] {
            assert!(!paved([x, y]));
        }
    }
    // Renumbering the nodes swaps the order in which the ends are fitted.
    let mut reversed = segments;
    for road in &mut reversed {
        road.nodes = road.nodes.map(|node| 6 - node);
    }
    let other = render_network(&reversed);
    for (a, b) in network.roads.iter().zip(&other.roads) {
        let area = |shapes: &Option<StreetShapes>| {
            polygons_area(&local(&shapes.as_ref().unwrap().surface))
        };
        close(area(a), area(b));
    }
    for id in [2, 4] {
        let join = &network.junctions[&id];
        let center = &join
            .markings
            .iter()
            .find(|m| m.0 == MarkingKind::Center)
            .unwrap()
            .1;
        assert!(center.iter().all(|&p| frame().local(p)[1].abs() < 0.01));
        let lanes = join
            .markings
            .iter()
            .filter(|m| m.0 == MarkingKind::Lane)
            .collect::<Vec<_>>();
        assert_eq!(lanes.len(), 2);
        for (_, line) in lanes {
            for &p in line {
                close(frame().local(p)[1].abs(), 3.);
            }
        }
    }
    assert!(network.roads.iter().all(Option::is_some));
}

#[test]
fn connectivity_uses_direct_ordered_lanes_in_travel_direction() {
    let trunk = road(&[("oneway", "-1"), ("lanes", "5")]);
    let two = road(&[("oneway", "yes"), ("lanes", "2")]);
    let three = road(&[("oneway", "-1"), ("lanes", "3")]);
    let line = east(50.);
    let segments = [&trunk, &two, &three].map(|section| RoadSegment {
        nodes: [1, 2],
        line: &line,
        section,
        signals: &[],
        crossings: &[],
    });
    let ends = network::Ends::from([(1, vec![(0, 0), (1, 0), (2, 1)])]);
    let ids = |i| [100, 200, 300][i];
    let mut c = Connectivity::default();
    for invalid in ["0:1", "1:0", "1:(2", "1:1|", "bw:1", "1:1,"] {
        assert!(!c.insert(1, 100, 200, invalid));
    }
    assert!(c.insert(1, 100, 200, "1:1,(2)|2:2"));
    assert!(c.at_nodes(&ends, &segments, &ids).is_empty());
    assert!(c.insert(1, 100, 300, "3:1|4:2|5:3"));
    let g = c.at_nodes(&ends, &segments, &ids);
    assert_eq!(g[&1].trunk, 0);
    assert_eq!(g[&1].starts, [0, 3, 0]);
    assert!(c.at_nodes(&ends, &segments, &|_| 100).is_empty());
    c.insert(1, 100, 200, "2:1|3:2");
    assert!(c.at_nodes(&ends, &segments, &ids).is_empty());

    let merge = network::Ends::from([(2, vec![(0, 1), (1, 1), (2, 0)])]);
    for mapping in [
        "1:1|2:2",
        "1:2|2:4",
        "1:2|2:2",
        "1:2|2:1",
        "1:1|2:2,(6)",
        "1:1,2|2:2",
        "1:(1)|2:2",
    ] {
        let mut c = Connectivity::default();
        c.insert(2, 200, 100, mapping);
        c.insert(2, 300, 100, "1:(1),(2),3|2:4|3:5");
        let g = c.at_nodes(&merge, &segments, &ids);
        if mapping == "1:1|2:2" {
            assert_eq!(g[&2].starts, [0, 0, 2]);
        } else {
            assert!(g.is_empty(), "{mapping}");
        }
    }
}

#[test]
fn connectivity_places_the_shared_lane_at_the_correct_branch() {
    // Five lanes feed three two-lane branches. The middle branch shares
    // lane 2 with the left exit, so its divider starts between lanes 2 and 3.
    let five = road(&[("oneway", "yes"), ("lanes", "5")]);
    let two = road(&[("oneway", "yes"), ("lanes", "2")]);
    let lines = [
        frame().line(&[[-100., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [100., 45.]]),
        east(100.),
        frame().line(&[[0., 0.], [100., -45.]]),
    ];
    let segments = [0, 1, 2, 3].map(|i| RoadSegment {
        nodes: if i == 0 { [0, 1] } else { [1, i as i64 + 1] },
        line: &lines[i],
        section: if i == 0 { &five } else { &two },
        signals: &[],
        crossings: &[],
    });
    let mut c = Connectivity::default();
    let render = |c: &Connectivity| {
        render_network_with_connectivity(&segments, &[], c, |i| i as i64 + 10)
            .junctions
            .remove(&1)
            .unwrap()
            .markings
    };
    let fallback = render(&c);
    c.insert(1, 10, 11, "1:1|2:2");
    c.insert(1, 10, 12, "2:1|3:2");
    assert_eq!(render(&c), fallback);
    c.insert(1, 10, 13, "4:1|5:2");
    let marked = render(&c);
    assert_ne!(marked, fallback);
    let mid = marked
        .iter()
        .find(|(_, l)| frame().local(*l.last().unwrap())[1].abs() < 0.01)
        .unwrap();
    close(frame().local(mid.1[0])[1], 1.5);
    c.insert(1, 10, 12, "1:1|2:2");
    assert_eq!(render(&c), fallback);
}

#[test]
fn revolutiei_keeps_five_lanes_between_the_merge_and_split() {
    // The short right exit continues past a driveway before clearing the left exit.
    // Approximate surveyed points in metres, rotated so the trunk heads east.
    let five = road(&[
        ("highway", "secondary"),
        ("oneway", "yes"),
        ("lanes", "5"),
        ("turn:lanes", "left|through|right|right|right"),
    ]);
    let three = road(&[("highway", "secondary"), ("oneway", "yes"), ("lanes", "3")]);
    let two = road(&[("highway", "secondary"), ("oneway", "yes"), ("lanes", "2")]);
    let side = road(&[("highway", "service"), ("lanes", "1")]);
    let lines = [
        east(13.2),
        frame().line(&[
            [-23., 16.5],
            [-17.7, 8.8],
            [-14., 4.8],
            [-10.4, 2.9],
            [-6., 1.2],
            [0., 0.],
        ]),
        frame().line(&[[-28.7, 0.6], [0., 0.]]),
        frame().line(&[[13.2, 0.], [83., -1.6]]),
        frame().line(&[[13.2, 0.], [27.5, -1.9]]),
        frame().line(&[
            [27.5, -1.9],
            [36., -4.7],
            [42., -7.5],
            [49., -11.8],
            [60., -22.],
            [67., -47.],
        ]),
        frame().line(&[[27.5, -1.9], [28., -22.]]),
    ];
    let segments = [0, 1, 2, 3, 4, 5, 6].map(|i| RoadSegment {
        nodes: [[1, 2], [3, 1], [4, 1], [2, 5], [2, 6], [6, 7], [6, 8]][i],
        line: &lines[i],
        section: [&five, &three, &two, &two, &three, &three, &side][i],
        signals: &[],
        crossings: &[],
    });
    let mut c = Connectivity::default();
    c.insert(1, 11, 10, "1:(1),(2),3|2:4|3:5");
    c.insert(1, 12, 10, "1:(1),2|2:(3),4,(5)");
    c.insert(2, 10, 13, "1:1|2:2");
    c.insert(2, 10, 14, "3:1|4:2|5:3");
    let network = render_network_with_connectivity(&segments, &[], &c, |i| i as i64 + 10);
    assert!(network.roads.iter().all(Option::is_some));
    assert!(network.junctions.contains_key(&6));
    let untagged = render_network(&segments);
    for node in [1, 2] {
        assert_eq!(
            network.junctions[&node].markings,
            untagged.junctions[&node].markings
        );
    }
    let surface = |i: usize| local(&network.roads[i].as_ref().unwrap().surface);
    for (i, j) in [(1, 2), (3, 4), (3, 5)] {
        let mut both = surface(i);
        both.extend(surface(j));
        let overlap = polygons_area(&both) - polygons_area(&both.simplify_shape(FillRule::NonZero));
        assert!(
            overlap < 1.,
            "branches {i} and {j} overlap by {overlap} square metres"
        );
    }
    for (node, x) in [(1, 0.), (2, 13.2)] {
        let join = &network.junctions[&node];
        assert_eq!(join.markings.len(), 4);
        let mut offsets = Vec::new();
        for (_, mark) in &join.markings {
            let points = mark.iter().map(|&p| frame().local(p)).collect::<Ring>();
            let y = points[0][1];
            for &p in &points {
                if (p[0] - x).abs() < 5. {
                    close(p[1], y);
                }
            }
            offsets.push(y);
        }
        offsets.sort_by(f64::total_cmp);
        for (y, lane) in offsets.iter().zip([-1.5, -0.5, 0.5, 1.5]) {
            close(*y, 3.25 * lane);
        }
    }
    let seam = &network.junctions[&2].markings;
    assert!(
        seam.iter()
            .any(|(_, line)| frame().local(*line.last().unwrap())[0] > 30.)
    );
    // A placed branch blocks the whole adjustment, including the opposite end.
    let mut fixed = three.clone();
    fixed.placed = true;
    let mut blocked = segments;
    blocked[4].section = &fixed;
    let fallback = render_network(&blocked);
    assert_ne!(
        network.junctions[&1].markings,
        fallback.junctions[&1].markings
    );
}

#[test]
fn left_and_asymmetric_turn_pockets_leave_the_through_divider_in_place() {
    let narrow = road(&[("oneway", "yes"), ("lanes", "2")]);
    let before = frame().line(&[[-60., 0.], [0., 0.]]);
    let after = east(60.);
    for (lanes, turns, widths, expected) in [
        ("3", "left|through|through", "2.5|3|3", 1.25),
        ("4", "left|through|through|right", "3|3|3|3", 0.),
        ("4", "left|through|through|right", "2.5|3|3|3.5", -0.5),
        ("4", "left|through|through|right", "3.5|3|3|2.5", 0.5),
    ] {
        let mut wide = road(&[
            ("oneway", "yes"),
            ("lanes", lanes),
            ("turn:lanes", turns),
            ("width:lanes", widths),
        ]);
        let mut shifts = PocketShifts::default();
        shifts.observe(&[(1, &before, &narrow, 1), (2, &after, &wide, 0)]);
        let shift = shifts.resolve().get(&2).copied().unwrap_or_default();
        close(shift, expected);
        wide.shift(shift);
        let join = render_network(&[
            segment([1, 2], &before, &narrow),
            segment([2, 3], &after, &wide),
        ]);
        let marks = &join.junctions[&2].markings;
        assert_eq!(marks.len(), 1);
        for &p in &marks[0].1 {
            assert!(
                frame().local(p)[1].abs() < 0.001,
                "{widths} {:?}",
                frame().local(p)
            );
        }
    }
}

#[test]
fn a_y_junction_and_a_roundabout_keep_their_own_approaches() {
    let main = road(&[("lanes", "4")]);
    let two = road(&[("lanes", "2")]);
    let ring = road(&[("junction", "roundabout"), ("lanes", "2")]);
    let lines = [
        frame().line(&[[-60., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [45., -19.]]),
        frame().line(&[[45., 19.], [0., 0.]]),
        frame().line(&[[0., 0.], [2., -12.], [9., -21.]]),
        frame().line(&[[9., 21.], [2., 12.], [0., 0.]]),
    ];
    let ends = network::Ends::from([(1, vec![(0, 1), (1, 0), (2, 1)])]);
    for (section, i) in [(&two, 1), (&ring, 3)] {
        let roads = [
            segment([2, 1], &lines[0], &main),
            segment([1, 3], &lines[i], section),
            segment([4, 1], &lines[i + 1], section),
        ];
        let (splits, moved) = divided::align(&roads, &ends);
        assert!(splits.is_empty() && moved.is_empty());
        let network = render_network(&roads);
        let join = &network.junctions[&1];
        assert_eq!(join.carriageway.len(), 1);
        assert!(network.roads.iter().all(Option::is_some));
        assert!(join.trims.iter().all(|&d| d > 0.));
    }
}

#[test]
fn an_inner_sidewalk_or_parking_strip_stays_off_the_other_carriageway() {
    // A two-lane road divides around an island, with a sidewalk or parking on it.
    let main = road(&[("lanes", "2")]);
    let lines = [
        frame().line(&[[-60., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [30., -4.], [90., -8.]]),
        frame().line(&[[90., 8.], [30., 4.], [0., 0.]]),
        frame().line(&[[0., 0.], [30., 4.], [90., 8.]]),
    ];
    for (inner, outer, value) in [
        ("sidewalk:left", "sidewalk:right", "yes"),
        ("parking:left", "parking:right", "lane"),
    ] {
        for (side, other, moves) in [(inner, outer, false), (outer, inner, true)] {
            let one = |oneway, side| road(&[("oneway", oneway), ("lanes", "1"), (side, value)]);
            let out = one("yes", side);
            // Drawn against its traffic, the same strip is on the other side of the way.
            for (line, nodes, at, back) in [
                (&lines[2], [4, 1], 1, one("yes", side)),
                (&lines[3], [1, 4], 0, one("-1", other)),
            ] {
                let roads = [
                    segment([2, 1], &lines[0], &main),
                    segment([1, 3], &lines[1], &out),
                    segment(nodes, line, &back),
                ];
                let ends = network::Ends::from([(1, vec![(0, 1), (1, 0), (2, at)])]);
                assert_eq!(!divided::align(&roads, &ends).0.is_empty(), moves, "{side}");
                let network = render_network(&roads);
                let mut both = Vec::new();
                for road in &network.roads[1..] {
                    both.extend(local(&road.as_ref().unwrap().surface));
                }
                let overlap =
                    polygons_area(&both) - polygons_area(&both.simplify_shape(FillRule::NonZero));
                assert!(overlap < 1., "{side} overlaps by {overlap} square metres");
            }
        }
    }
}

#[test]
fn crossings_move_with_a_carriageway_beside_the_median() {
    // As on Bucharest's road at 26.1558, 44.4288: one crossing halfway along a
    // branch, another at the node where a tag change splits that branch.
    let main = road(&[("lanes", "4")]);
    let branch = road(&[("lanes", "2"), ("oneway", "yes")]);
    let lines = [
        frame().line(&[[-60., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [15., -2.]]),
        frame().line(&[[15., -2.], [90., -12.]]),
        frame().line(&[[90., 12.], [0., 0.]]),
        // The mapped path shares both crossing nodes and stays where it is.
        frame().line(&[[15., -12.], [15., -2.], [12., 1.6], [12., 12.]]),
    ];
    let path = road(&[("highway", "footway")]);
    let segments = [0, 1, 2, 3, 4].map(|i| {
        let nodes = [[2, 1], [1, 3], [3, 4], [5, 1], [-6, -7]][i];
        segment(
            nodes,
            &lines[i],
            [&main, &branch, &branch, &branch, &path][i],
        )
    });
    let at = [[15., -2.], [12., 1.6], [-30., 0.]];
    let crossings = at.map(|[x, y]| Crossing {
        way_id: 1,
        structure: Structure::default(),
        line: frame().line(&[[x, y - 1.], [x, y + 1.]]),
        at: Some(frame().world([x, y])),
        mapped: false,
    });
    let network = render_network_with_crossings(&segments, &crossings);
    let widths = network
        .crossings
        .iter()
        .map(|c| {
            line_length(
                &c.lines[0]
                    .iter()
                    .map(|&p| frame().local(p))
                    .collect::<Ring>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(widths.len(), 3, "{widths:?}");
    assert!(network.crossings.iter().all(|c| !c.polygons.is_empty()));
}

#[test]
fn mihai_bravu_keeps_the_shared_lane_clear_until_the_branches_part() {
    // Four lanes feed a two-lane underpass and a three-lane surface road.
    // The overlap continues beyond the ends of the junction curves.
    let sections =
        ["4", "2", "3"].map(|n| road(&[("highway", "primary"), ("oneway", "yes"), ("lanes", n)]));
    let lines = [
        frame().line(&[[-11.9, 36.7], [0., -1.4]]),
        frame().line(&[[0., -1.4], [6.9, -21.2], [11.4, -36.2], [40., -130.]]),
        frame().line(&[[0., -1.4], [1.4, -18.2], [16., -81.]]),
    ];
    let segments = [0, 1, 2].map(|i| RoadSegment {
        nodes: [[0, 1], [1, 2], [1, 3]][i],
        line: &lines[i],
        section: &sections[i],
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    let route = [[0., 0.], [3., -15.4], [5.2, -21.7]];
    for (kind, line) in network.junctions[&1]
        .markings
        .iter()
        .chain(network.roads.iter().flatten().flat_map(|r| &r.markings))
    {
        if *kind == MarkingKind::Lane {
            let lane: Vec<_> = line.iter().map(|&p| frame().local(p)).collect();
            for point in route {
                assert!(markings::project(&lane, point).0 > 0.8, "{lane:?}");
            }
        }
    }
}

#[test]
fn two_way_fork_keeps_centre_lines_out_of_the_other_branch() {
    let section = road(&[("lanes", "2")]);
    let lines = [[-50., 0.], [50., 15.], [50., -15.]].map(|end| frame().line(&[[0., 0.], end]));
    let arms = lines.each_ref().map(|line| Arm {
        line,
        section: &section,
        at_start: true,
        beyond: None,
    });
    let j = junction(&arms).unwrap();
    assert_eq!(j.markings.len(), 2);
    for (kind, line) in j.markings {
        assert_eq!(kind, MarkingKind::Center);
        assert!(line.iter().all(|&p| frame().local(p)[0] > 0.));
    }
}

#[test]
fn shared_lanes_do_not_paint_two_dividers_across_a_fork() {
    for merging in [false, true] {
        let ring = road(&[("junction", "roundabout"), ("lanes", "2")]);
        let exit = road(&[("oneway", "yes"), ("lanes", "2")]);
        let lines = [[-100., 0.], [100., 0.], [100., -70.]].map(|end| {
            let mut line = frame().line(&[[0., 0.], end]);
            if merging == (end[0] > 0.) {
                line.reverse();
            }
            line
        });
        let arms = [0, 1, 2].map(|i| Arm {
            line: &lines[i],
            section: if i == 2 { &exit } else { &ring },
            at_start: (i != 0) != merging,
            beyond: None,
        });
        let j = junction(&arms).unwrap();
        assert_eq!(j.markings.len(), 2);
        for (kind, line) in j.markings {
            assert_eq!(kind, MarkingKind::Lane);
            assert!(line.iter().all(|&p| frame().local(p)[0] > 0.));
        }
    }
}

#[test]
fn unequal_median_does_not_connect_opposing_lane_dividers() {
    // Strada Horea: each carriageway has as many lanes as the whole trunk.
    let trunk = road(&[("lanes", "4")]);
    let wide = road(&[("oneway", "yes"), ("lanes", "4")]);
    let two = road(&[("oneway", "yes"), ("lanes", "2")]);
    let lines = [
        frame().line(&[[-100., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [100., -40.]]),
        frame().line(&[[100., 40.], [0., 0.]]),
    ];
    for (back, count) in [(&wide, 0), (&two, 1)] {
        let sections = [&trunk, &wide, back];
        let arms = [0, 1, 2].map(|i| Arm {
            line: &lines[i],
            section: sections[i],
            at_start: i == 1,
            beyond: None,
        });
        let j = junction(&arms).unwrap();
        assert_eq!(j.markings.len(), count);
        for (kind, line) in j.markings {
            assert_eq!(kind, MarkingKind::Lane);
            assert!(line.iter().all(|&p| frame().local(p)[1] > 0.));
        }
    }
}

#[test]
fn bratianu_keeps_dividers_out_of_the_adjacent_approach() {
    // Three one-way approaches converge on two exits. The two-lane
    // approach ends inside the four-lane road's usual marking extent.
    let lines = [
        frame().line(&[[-40., 85.], [-10., 41.], [-4., 30.], [-1., 16.], [0., 0.]]),
        frame().line(&[[3.4, 60.], [0., 0.]]),
        frame().line(&[[55., 27.], [26., 31.], [10., 22.], [3., 12.], [0., 0.]]),
        frame().line(&[[0., 0.], [1., -10.], [16., -30.]]),
        frame().line(&[[0., 0.], [-5., -60.]]),
    ];
    let sections = ["4", "2", "3", "3", "3"].map(|n| road(&[("oneway", "yes"), ("lanes", n)]));
    let segments = [0, 1, 2, 3, 4].map(|i| RoadSegment {
        nodes: if i < 3 {
            [i as i64 + 1, 0]
        } else {
            [0, i as i64 + 1]
        },
        line: &lines[i],
        section: &sections[i],
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    let approach = network.roads[0].as_ref().unwrap();
    let dividers = approach
        .markings
        .iter()
        .filter(|(k, _)| *k == MarkingKind::Lane)
        .collect::<Vec<_>>();
    assert_eq!(dividers.len(), 3);
    for (_, line) in dividers {
        for &p in line {
            let [x, y] = frame().local(p);
            assert!(x <= y * 3.4 / 60. - 2.99, "{x} {y}");
        }
    }
}

#[test]
fn median_dividers_stop_outside_opposing_lanes_beyond_the_junction() {
    // At a shallow split the inner lanes still overlap beyond both trims.
    let trunk = road(&[("lanes", "4")]);
    let wide = road(&[("oneway", "yes"), ("lanes", "4")]);
    let lines = [
        frame().line(&[[-100., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [100., -8.]]),
        frame().line(&[[100., 8.], [0., 0.]]),
    ];
    let segments = [0, 1, 2].map(|i| RoadSegment {
        nodes: [[1, 2], [2, 3], [4, 2]][i],
        line: &lines[i],
        section: if i == 0 { &trunk } else { &wide },
        signals: &[],
        crossings: &[],
    });
    let network = render_network(&segments);
    for (i, sign) in [(1, -1.), (2, 1.)] {
        let road = network.roads[i].as_ref().unwrap();
        let lanes = road
            .markings
            .iter()
            .filter(|(k, _)| *k == MarkingKind::Lane)
            .collect::<Vec<_>>();
        assert_eq!(lanes.len(), 3);
        for (_, line) in lanes {
            for &p in line {
                let [x, y] = frame().local(p);
                assert!(sign * y > 0. && sign * y + 0.08 * x >= 5.99, "{x} {y}");
            }
        }
    }
}

#[test]
fn widening_median_ends_on_the_parallel_lanes() {
    // Horea widens from two lanes to four in each direction. The mapped
    // diagonals end about 13 m from the node, beyond the usual width taper.
    let trunk = road(&[("lanes", "4")]);
    let wide = road(&[("oneway", "yes"), ("lanes", "4")]);
    let lines = [
        frame().line(&[[-25., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [12., -5.], [55., -5.]]),
        frame().line(&[[55., 5.], [12., 5.], [0., 0.]]),
    ];
    let arms = [0, 1, 2].map(|i| Arm {
        line: &lines[i],
        section: if i == 0 { &trunk } else { &wide },
        at_start: i == 1,
        beyond: None,
    });
    let j = junction(&arms).unwrap();
    for cut in &j.trims[1..] {
        assert!(*cut >= 13. && *cut <= 14.1, "{cut}");
    }
}

#[test]
fn parking_stays_at_the_curb_as_a_third_lane_opens() {
    // Avram Iancu, Cluj. The parking boundary is outside the opening lane.
    let section = |n| {
        road(&[
            ("lanes", n),
            ("lanes:backward", "1"),
            ("parking:lane:right", "parallel"),
        ])
    };
    let a = section("3");
    let b = section("4");
    let first = frame().line(&[[-50., 0.], [0., 0.]]);
    let second = east(50.);
    let mut arms = [
        Arm {
            line: &first,
            section: &a,
            at_start: false,
            beyond: None,
        },
        Arm {
            line: &second,
            section: &b,
            at_start: true,
            beyond: None,
        },
    ];
    for _ in 0..2 {
        let j = junction(&arms).unwrap();
        assert_eq!(
            j.markings
                .iter()
                .filter(|(k, _)| *k == MarkingKind::Lane)
                .count(),
            1
        );
        let (_, line) = j
            .markings
            .iter()
            .find(|(k, _)| *k == MarkingKind::Parking)
            .unwrap();
        assert!(line.iter().all(|&p| frame().local(p)[1] < -4.4));
        arms.reverse();
    }
}

#[test]
fn short_split_does_not_pull_a_divider_into_a_dropped_middle_lane() {
    // A private access cuts one arm of Piața Ștefan cel Mare before the
    // carriageways separate. The other branch can keep its own divider.
    let five = road(&[("oneway", "yes"), ("lanes", "5")]);
    let two = road(&[("oneway", "yes"), ("lanes", "2")]);
    let lines = [
        frame().line(&[[-14., 0.], [0., 0.]]),
        frame().line(&[[0., 0.], [12., 2.]]),
        frame().line(&[[0., 0.], [60., -15.]]),
    ];
    let arms = [0, 1, 2].map(|i| Arm {
        line: &lines[i],
        section: if i == 0 { &five } else { &two },
        at_start: i != 0,
        beyond: None,
    });
    let j = junction(&arms).unwrap();
    assert_eq!(j.markings.len(), 1);
    assert!(j.markings[0].1.iter().all(|&p| frame().local(p)[1] < -1.5));
}

#[test]
fn staggered_crossing_omits_only_an_isolated_centerline() {
    // Mureș is one-way except for the few metres between the two
    // arms of Ulpia Traiana. Keep both directions for crossing traffic.
    let one = road(&[("oneway", "yes")]);
    let two = road(&[("oneway", "no"), ("lanes", "2")]);
    let side = road(&[("lanes", "1")]);
    for (length, exit, marked) in [(7.2, &one, false), (7.2, &two, true), (20., &one, true)] {
        let lines = [
            frame().line(&[[-80., 0.], [0., 0.]]),
            frame().line(&[[0., 0.], [length, 0.]]),
            frame().line(&[[length, 0.], [80., 0.]]),
            frame().line(&[[0., 0.], [0., -40.]]),
            frame().line(&[[length, 40.], [length, 0.]]),
        ];
        let segments = [0, 1, 2, 3, 4].map(|i| RoadSegment {
            nodes: [[1, 2], [2, 3], [3, 4], [2, 5], [6, 3]][i],
            line: &lines[i],
            section: [&one, &two, exit, &side, &side][i],
            signals: &[],
            crossings: &[],
        });
        let network = render_network(&segments);
        let link = network.roads[1].as_ref().unwrap();
        assert_eq!(link.parts.len(), 2);
        assert_eq!(
            link.markings
                .iter()
                .any(|(kind, _)| *kind == MarkingKind::Center),
            marked,
            "{length} m, trims {:?}",
            link.trims
        );
    }
}

#[test]
fn explicit_two_way_road_keeps_a_return_lane_when_one_count_repeats_the_total() {
    // Jiul at Splaiul Nicolae Titulescu. The unqualified turn arrows
    // don't say which direction they belong to on a two-way road.
    for (oneway, extra, expected) in [
        ("no", ("turn:lanes", "left|right"), [1, 1]),
        ("no", ("lanes:backward", "0"), [2, 0]),
        ("yes", ("turn:lanes", "left|right"), [2, 0]),
        ("no", ("turn:lanes:forward", "left|right"), [2, 0]),
    ] {
        let section = CrossSection::read(&[
            ("highway", "secondary"),
            ("oneway", oneway),
            ("lanes", "2"),
            ("lanes:forward", "2"),
            extra,
        ])
        .unwrap();
        assert_eq!(
            [Direction::Forward, Direction::Backward].map(|d| section.lanes(d)),
            expected
        );
    }
}

#[test]
fn curved_exit_keeps_the_fork_clear_between_separate_lane_groups() {
    // At Domășnean the outer two lanes leave together. Their divider
    // sweeps across the continuing pair before the branches separate.
    let section = |lanes| {
        CrossSection::read(&[("highway", "primary"), ("oneway", "yes"), ("lanes", lanes)]).unwrap()
    };
    let four = section("4");
    let two = section("2");
    let lines = [
        frame().line(&[
            [-42.9, -10.9],
            [-35.4, -11.],
            [-27.9, -10.3],
            [-20.6, -8.9],
            [-13.4, -6.6],
            [-6.6, -3.7],
            [0., 0.],
        ]),
        frame().line(&[
            [0., 0.],
            [6.4, 4.6],
            [12.4, 9.8],
            [17.7, 15.7],
            [22.3, 22.1],
            [26.2, 29.],
        ]),
        frame().line(&[
            [0., 0.],
            [12.8, 5.4],
            [16.4, 6.1],
            [19., 5.8],
            [21.9, 4.6],
            [25.5, 2.4],
            [40.5, -9.5],
            [43.9, -12.3],
        ]),
    ];
    let segments = [0, 1, 2].map(|i| RoadSegment {
        line: &lines[i],
        section: if i == 0 { &four } else { &two },
        nodes: [[0, 1], [1, 2], [1, 3]][i],
        signals: &[],
        crossings: &[],
    });
    let mut connections = Connectivity::default();
    connections.insert(1, 10, 11, "1:1|2:2");
    connections.insert(1, 10, 12, "3:1|4:2");
    let network =
        render_network_with_connectivity(&segments, &[], &connections, |i| [10, 11, 12][i]);
    let j = &network.junctions[&1];
    // Two full lanes on either side of the common edge. Measure
    // perpendicular to the incoming tangent at the split, in metres.
    let mut offsets = Vec::new();
    for (kind, line) in &j.markings {
        assert_eq!(*kind, MarkingKind::Lane);
        let points: Vec<_> = line.iter().map(|&p| frame().local(p)).collect();
        let normal = |p: [f64; 2]| 0.87 * p[1] - 0.49 * p[0];
        let along = |p: [f64; 2]| 0.87 * p[0] + 0.49 * p[1];
        let pair = points
            .windows(2)
            .find(|p| along(p[0]) <= 0. && along(p[1]) > 0.)
            .unwrap();
        offsets.push(normal(pair[0]));
    }
    offsets.sort_by(f64::total_cmp);
    assert_eq!(offsets.len(), 3);
    for pair in offsets.windows(2) {
        assert!((pair[1] - pair[0] - 3.5).abs() < 0.1);
    }
}

#[test]
fn shared_merge_does_not_squeeze_two_dividers_into_one_lane() {
    let section = |lanes| {
        CrossSection::read(&[("highway", "primary"), ("oneway", "yes"), ("lanes", lanes)]).unwrap()
    };
    let sections = [section("2"), section("3"), section("4")];
    let lines = [
        frame().line(&[
            [-26.2, -29.],
            [-19.7, -24.4],
            [-13.8, -19.2],
            [-8.5, -13.3],
            [-3.9, -6.9],
            [0., 0.],
        ]),
        frame().line(&[
            [36., -42.],
            [21.2, -29.8],
            [6.6, -17.8],
            [2.5, -12.6],
            [0.5, -7.],
            [0., 0.],
        ]),
        frame().line(&[
            [0., 0.],
            [2.3, 5.2],
            [3.8, 9.4],
            [5.7, 16.2],
            [6.9, 23.2],
            [7.4, 30.3],
            [7.2, 37.3],
        ]),
    ];
    let segments = [0, 1, 2].map(|i| RoadSegment {
        line: &lines[i],
        section: &sections[i],
        nodes: [[0, 2], [1, 2], [2, 3]][i],
        signals: &[],
        crossings: &[],
    });
    let mut c = Connectivity::default();
    c.insert(2, 10, 12, "1:(1),2|2:3,(4)");
    c.insert(2, 11, 12, "1:1|2:2,3|3:4");
    let network = render_network_with_connectivity(&segments, &[], &c, |i| [10, 11, 12][i]);
    let j = &network.junctions[&2];
    // The incoming branches share a lane. Independent divider curves
    // used to squeeze it to 1.6 m beside the node.
    assert_eq!(j.markings.len(), 3);
    for (i, (_, line)) in j.markings.iter().enumerate() {
        let local: Vec<_> = line.iter().map(|&p| frame().local(p)).collect();
        for (_, other) in &j.markings[..i] {
            for &p in other {
                assert!(markings::project(&local, frame().local(p)).0 > 3.);
            }
        }
    }
}

#[test]
fn a_new_lane_does_not_inherit_the_edge_of_a_disappearing_side_strip() {
    let wide = road(&[("oneway", "yes"), ("lanes", "3")]);
    let first = frame().line(&[[-50., 0.], [0., 0.]]);
    let second = east(50.);
    for side in [("parking:right", "lane"), ("cycleway:right", "lane")] {
        let narrow = road(&[("oneway", "yes"), ("lanes", "2"), side]);
        let mut roads = [
            segment([1, 2], &first, &narrow),
            segment([2, 3], &second, &wide),
        ];
        for _ in 0..2 {
            let network = render_network(&roads);
            let markings = &network.junctions[&2].markings;
            assert_eq!(markings.len(), 1);
            assert_eq!(markings[0].0, MarkingKind::Lane);
            roads.reverse();
        }
    }
}

#[test]
fn an_unmarked_cross_street_interrupts_lane_dividers_but_a_driveway_does_not() {
    let main = road(&[("lanes", "4")]);
    let side = road(&[("highway", "service"), ("lane_markings", "no")]);
    let lines =
        [[-50., 0.], [50., 0.], [0., -30.], [0., 30.]].map(|end| frame().line(&[[0., 0.], end]));
    let arms = [0, 1, 2, 3].map(|i| Arm {
        line: &lines[i],
        section: if i < 2 { &main } else { &side },
        at_start: true,
        beyond: None,
    });
    let count = |arms: &[Arm<'_>]| {
        junction(arms)
            .unwrap()
            .markings
            .iter()
            .filter(|(k, _)| *k == MarkingKind::Lane)
            .count()
    };
    assert_eq!(count(&arms[..3]), 2);
    assert_eq!(count(&arms), 0);
}

#[test]
fn matching_turn_pockets_continue_past_a_restricted_driveway() {
    let section = |turns| road(&[("oneway", "yes"), ("lanes", "3"), ("turn:lanes", turns)]);
    let pocket = section("left|through|through");
    let merge = section("merge_to_right|through|through");
    assert!(pocket.continues_turn_pocket(&pocket));
    assert!(!merge.continues_turn_pocket(&merge));
    assert!(!pocket.continues_turn_pocket(&section("left|left;through|through")));
}
