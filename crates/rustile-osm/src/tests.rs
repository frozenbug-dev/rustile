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
    let (store, tagged) = read_nodes(&path, |n, out: &mut Vec<i64>| out.push(n.id)).unwrap();
    assert!(store.len() > 10_000);
    assert_ne!(tagged, [] as [i64; 0]);
    let [min_lon, min_lat, max_lon, max_lat] = store.bounds().unwrap();
    assert!(min_lon > 7.0 && max_lon < 8.0 && min_lat > 43.0 && max_lat < 44.0);

    let missing = AtomicUsize::new(0);
    let ways = read_ways(&path, |w, out: &mut Vec<i64>| {
        if let OsmGeometry::Way { refs } = w.geometry {
            missing.fetch_add(
                refs.iter().filter(|r| store.get(**r).is_none()).count(),
                Ordering::Relaxed,
            );
        }
        out.push(w.id);
    })
    .unwrap();
    assert!(ways.len() > 1_000);
    assert_eq!(missing.load(Ordering::Relaxed), 0);
}
