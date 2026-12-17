//! Parking lot footprints in world coordinates, rounded before tile clipping.
use crate::{Frame, markings::distance};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::single::SingleFloatOverlay,
};
use rustile_geom::{Polygon, Ring, ring_signed_area};

/// Soften convex corners while keeping islands and narrow entrances intact.
pub fn round_parking_lot(polygon: Polygon) -> Vec<Polygon> {
    let Some(&origin) = polygon.first().and_then(|ring| ring.first()) else {
        return Vec::new();
    };
    let frame = Frame::new(origin);
    let mut local = polygon;
    for point in local.iter_mut().flatten() {
        *point = frame.local(*point);
    }
    let ring = &mut local[0];
    ring.dedup();
    if ring.first() == ring.last() {
        ring.pop();
    }
    let winding = ring_signed_area(ring).signum();
    let mut rounded = Ring::new();
    for (i, &p) in ring.iter().enumerate() {
        let a = ring[(i + ring.len() - 1) % ring.len()];
        let b = ring[(i + 1) % ring.len()];
        let turn = (p[0] - a[0]) * (b[1] - p[1]) - (p[1] - a[1]) * (b[0] - p[0]);
        let (before, after) = (distance(a, p), distance(p, b));
        // Ignore gentle bends. Limit each cut to 2 m and less than half of
        // either edge so consecutive curves cannot cross on short edges.
        if turn * winding <= 0.2 * before * after {
            rounded.push(p);
            continue;
        }
        let cut = 2_f64.min(0.45 * before.min(after));
        for step in 0..=4 {
            let t = f64::from(step) / 4.;
            rounded.push([0, 1].map(|j| {
                p[j] + cut
                    * ((1. - t).powi(2) * (a[j] - p[j]) / before + t * t * (b[j] - p[j]) / after)
            }));
        }
    }
    // A nearby island or concave edge can reach into the rounded corner.
    rounded
        .overlay(&local, OverlayRule::Intersect, FillRule::EvenOdd)
        .into_iter()
        .map(|rings| rings.iter().map(|r| frame.line(r)).collect())
        .collect()
}
