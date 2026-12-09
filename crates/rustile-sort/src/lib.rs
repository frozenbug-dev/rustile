//! Sorting of rendered features into tile order.
//!
//! Every feature piece gets a `u64` key packing `(tile id, layer, sort key)`. Sorting by it puts
//! tiles in `PMTiles` (Hilbert) order, layers in profile order, and features by the profile's sort
//! key. M1 sorts in memory; the external (spill-to-disk) sort arrives in M3 behind this API.

use rayon::prelude::*;

const LAYER_BITS: u32 = 8;
const SORT_BITS: u32 = 24;
const SORT_MIN: i32 = -(1 << (SORT_BITS - 1));
const SORT_MAX: i32 = (1 << (SORT_BITS - 1)) - 1;

/// Highest zoom whose tile ids fit the key (ids of z15 are below 2^31).
pub const MAX_ZOOM: u8 = 15;

/// Packs a sort key. `sort_key` is clamped to 24 bits.
#[must_use]
pub fn pack_key(tile_id: u64, layer: u8, sort_key: i32) -> u64 {
    debug_assert!(tile_id < 1 << 32, "tile id {tile_id} does not fit the key");
    let sort = (sort_key.clamp(SORT_MIN, SORT_MAX) - SORT_MIN) as u64;
    (tile_id << (LAYER_BITS + SORT_BITS)) | (u64::from(layer) << SORT_BITS) | sort
}

/// The tile id part of a packed key.
#[must_use]
pub fn key_tile_id(key: u64) -> u64 {
    key >> (LAYER_BITS + SORT_BITS)
}

/// One feature piece waiting to be sorted.
#[derive(Debug)]
pub struct Entry<T> {
    pub key: u64,
    /// Tie-breaker for a deterministic output: source element and emission index.
    pub source: u64,
    pub item: T,
}

/// Sorts entries into output order, in parallel.
pub fn sort<T: Send>(entries: &mut [Entry<T>]) {
    entries.par_sort_unstable_by_key(|e| (e.key, e.source));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_orders_by_tile_then_layer_then_sort_key() {
        let mut keys = [
            pack_key(2, 0, -5),
            pack_key(1, 1, i32::MIN),
            pack_key(1, 0, 100),
            pack_key(1, 0, -100),
        ];
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                pack_key(1, 0, -100),
                pack_key(1, 0, 100),
                pack_key(1, 1, i32::MIN),
                pack_key(2, 0, -5)
            ]
        );
        assert_eq!(key_tile_id(pack_key(123_456, 7, 9)), 123_456);
    }
}
