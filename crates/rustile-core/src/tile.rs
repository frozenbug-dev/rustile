/// A point in normalized Web Mercator space: `x` and `y` in `0.0..=1.0`, `y` pointing south.
pub type WorldPoint = [f64; 2];

/// A tile address in the XYZ scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileCoord {
    #[must_use]
    pub const fn new(z: u8, x: u32, y: u32) -> Self {
        Self { z, x, y }
    }

    /// The `PMTiles` tile id: tiles of lower zooms first, then along a Hilbert curve.
    ///
    /// Sorting by this id gives the write order `PMTiles` readers expect, and keeps tiles that
    /// are close in space close in the archive.
    #[must_use]
    pub fn tile_id(self) -> u64 {
        let z = u32::from(self.z);
        // Number of tiles in all zoom levels below `z`: (4^z - 1) / 3.
        let base = ((1u64 << (2 * z)) - 1) / 3;
        base + hilbert_xy2d(1u64 << z, u64::from(self.x), u64::from(self.y))
    }
}

fn hilbert_xy2d(n: u64, mut x: u64, mut y: u64) -> u64 {
    let mut d = 0;
    let mut s = n / 2;
    while s > 0 {
        let rx = u64::from(x & s > 0);
        let ry = u64::from(y & s > 0);
        d += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = s - 1 - (x & (s - 1));
                y = s - 1 - (y & (s - 1));
            }
            std::mem::swap(&mut x, &mut y);
        }
        s /= 2;
    }
    d
}

/// Converts WGS84 longitude and latitude (degrees) to [`WorldPoint`].
#[must_use]
pub fn lon_lat_to_world(lon: f64, lat: f64) -> WorldPoint {
    const MAX_LAT: f64 = 85.051_128_779_806_59;
    let lat = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
    let x = (lon + 180.0) / 360.0;
    let y = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0;
    [x, y]
}

impl TileCoord {
    /// Converts a [`WorldPoint`] back to WGS84 longitude and latitude (degrees).
    #[must_use]
    pub fn world_to_lon_lat(p: WorldPoint) -> (f64, f64) {
        let lon = p[0] * 360.0 - 180.0;
        let n = std::f64::consts::PI * (1.0 - 2.0 * p[1]);
        let lat = n.sinh().atan().to_degrees();
        (lon, lat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_ids_match_pmtiles_spec() {
        // Values from the PMTiles v3 spec test suite.
        assert_eq!(TileCoord::new(0, 0, 0).tile_id(), 0);
        assert_eq!(TileCoord::new(1, 0, 0).tile_id(), 1);
        assert_eq!(TileCoord::new(1, 0, 1).tile_id(), 2);
        assert_eq!(TileCoord::new(1, 1, 1).tile_id(), 3);
        assert_eq!(TileCoord::new(1, 1, 0).tile_id(), 4);
        assert_eq!(TileCoord::new(2, 0, 0).tile_id(), 5);
        assert_eq!(TileCoord::new(12, 3423, 1763).tile_id(), 19_078_479);
    }

    #[test]
    fn projection_round_trips() {
        let p = lon_lat_to_world(7.42, 43.73);
        let (lon, lat) = TileCoord::world_to_lon_lat(p);
        assert!((lon - 7.42).abs() < 1e-9 && (lat - 43.73).abs() < 1e-9);
    }
}
