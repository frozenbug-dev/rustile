use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// Reads the Monaco extract when present (`mise run data:monaco`).
#[test]
fn reads_monaco_when_available() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
    if !path.exists() {
        return;
    }
    let pass1 = read_nodes_and_relations(
        &path,
        Vec::new,
        |n, out: &mut Vec<i64>| out.push(n.id),
        |out| out,
        |tags| tags.contains(&("type", "multipolygon")),
    )
    .unwrap();
    let tagged: Vec<i64> = pass1.results.into_iter().flatten().collect();
    let store = pass1.nodes;
    assert!(!pass1.relations.is_empty());
    assert!(store.len() > 10_000);
    assert_ne!(tagged, [] as [i64; 0]);
    let [min_lon, min_lat, max_lon, max_lat] = store.bounds().unwrap();
    // The header bbox is the extract's clip area; nodes of ways crossing it lie outside.
    let [h_min_lon, h_min_lat, h_max_lon, h_max_lat] = header_bounds(&path).unwrap().unwrap();
    assert!(h_min_lon > 7.0 && h_max_lon < 8.0 && h_min_lat > 43.0 && h_max_lat < 44.0);
    assert!(h_min_lon < h_max_lon && h_min_lat < h_max_lat);
    assert!(min_lon > 7.0 && max_lon < 8.0 && min_lat > 43.0 && max_lat < 44.0);

    let missing = AtomicUsize::new(0);
    let ways = read_ways(
        &path,
        Vec::new,
        |w, out: &mut Vec<i64>| {
            if let OsmGeometry::Way { refs } = w.geometry {
                missing.fetch_add(
                    refs.iter().filter(|r| store.get(**r).is_none()).count(),
                    Ordering::Relaxed,
                );
            }
            if !w.tags.is_empty() {
                out.push(w.id);
            }
        },
        |out| out.len(),
    )
    .unwrap();
    assert!(ways.iter().sum::<usize>() > 1_000);
    assert_eq!(missing.load(Ordering::Relaxed), 0);
}

#[test]
fn node_store_merges_unsorted_or_overlapping_chunks() {
    let chunk = |ids: &[i64]| NodeChunk {
        ids: ids.to_vec(),
        coords: ids.iter().map(|&i| [i as i32 * 10, 0]).collect(),
    };
    for chunks in [
        vec![chunk(&[5, 6]), chunk(&[1, 2, 3]), chunk(&[])],
        vec![chunk(&[3, 1]), chunk(&[2, 6, 5])],
        vec![chunk(&[1, 5]), chunk(&[2, 3, 6])],
    ] {
        let store = NodeStore::from_chunks(chunks);
        assert_eq!(store.len(), 5);
        for id in [1, 2, 3, 5, 6] {
            let p = store.get(id).unwrap();
            assert!((p[0] - lon_lat_to_world(id as f64 * 1e-6, 0.0)[0]).abs() < 1e-12);
        }
        for id in [0, 4, 7, -1] {
            assert!(store.get(id).is_none());
        }
    }
}
