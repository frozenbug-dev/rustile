//! How important a place is, from 0 to 1: from links between Wikipedia articles, or from its area.

/// Importance of Wikidata items, from Nominatim's Wikipedia importance file.
///
/// Two flat arrays sorted by item (5 bytes per item, about 18 MB for the whole file).
#[derive(Debug, Default)]
pub struct Importance {
    items: Vec<u32>,
    /// In percent, as written to the tiles.
    percent: Vec<u8>,
}

impl Importance {
    /// Takes `(item number, importance 0..=1)` in any order. A repeated item keeps its highest
    /// value: Wikipedia's language editions differ.
    #[must_use]
    pub fn new(entries: impl IntoIterator<Item = (u32, f32)>) -> Self {
        let mut all: Vec<(u32, u8)> = entries
            .into_iter()
            .map(|(item, v)| (item, (v.clamp(0.0, 1.0) * 100.0).round() as u8))
            .collect();
        // The highest value of each item comes first, and `dedup` keeps the first.
        all.sort_unstable_by_key(|&(item, v)| (item, std::cmp::Reverse(v)));
        all.dedup_by_key(|e| e.0);
        let (items, percent) = all.into_iter().unzip();
        Self { items, percent }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The importance in percent of a `wikidata` tag such as `Q243`.
    pub(crate) fn get(&self, wikidata: &str) -> Option<i32> {
        let item: u32 = wikidata.strip_prefix('Q')?.parse().ok()?;
        let i = self.items.binary_search(&item).ok()?;
        Some(i32::from(self.percent[i]))
    }
}

/// The importance in percent that an area of `area_m2` square Web Mercator meters suggests: 5 for
/// a hectare and 7 more for every tenfold, at most [`AREA_MOST`]. `None` below a hectare, where
/// size says nothing: a café mapped as a building is no more important than one mapped as a node.
pub(crate) fn of_area(area_m2: f64) -> Option<i32> {
    (area_m2 >= 1e4).then(|| ((5.0 + 7.0 * (area_m2 / 1e4).log10()) as i32).min(AREA_MOST))
}

/// Size alone never makes a place as important as a well-known sight.
const AREA_MOST: i32 = 39;

/// The first zoom of a named POI of this importance (in percent). On Romania about 330 POIs
/// reach 40, 50 reach 45 and 14 reach 50.
pub(crate) fn poi_zoom(percent: i32) -> u8 {
    match percent {
        60.. => 10,
        50.. => 11,
        45.. => 12,
        40.. => 13,
        _ => 14,
    }
}

/// The population of places that are typically this important (in percent), so that a small famous
/// place can be ordered among larger ones. A rough fit to Romania's towns and cities. `None` below
/// 45, where villages of any size score alike.
pub(crate) fn as_population(percent: i32) -> Option<i64> {
    (percent >= 45).then(|| 10f64.powf(4.2 + 0.07 * f64::from(percent - 49)) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_keep_their_highest_value() {
        let i = Importance::new([(243, 0.5), (30, 1.0), (243, 0.62), (7, 0.004)]);
        assert_eq!(i.len(), 3);
        assert_eq!(i.get("Q243"), Some(62));
        assert_eq!(i.get("Q30"), Some(100));
        assert_eq!(i.get("Q7"), Some(0));
        for missing in ["Q8", "243", "Q", "Q243;Q30", ""] {
            assert_eq!(i.get(missing), None, "{missing}");
        }
    }

    #[test]
    fn larger_areas_are_more_important_up_to_a_limit() {
        assert_eq!(of_area(9_999.0), None);
        assert_eq!(of_area(1e4), Some(5));
        assert_eq!(of_area(1e6), Some(19));
        assert_eq!(of_area(1e12), Some(AREA_MOST));
        assert_eq!(poi_zoom(AREA_MOST), 14);
    }
}
