//! The pick path: the order a picker visits bins in.
//!
//! Bins are walked floor by floor and zone by zone, aisle by aisle in an S shape: up the bays of
//! one aisle, back down the next, so a picker never walks an aisle's length empty-handed.
//! Within a bay, shelves are taken top to bottom in layout order. Sorting a pick list by this
//! sequence is what turns "a set of bins" into "a route".

use std::collections::HashMap;

use common_layout::{BinSpec, LayoutError, WarehouseConfig};

#[derive(Debug, Clone)]
pub struct PickPath {
    sequence: HashMap<String, i64>,
}

impl PickPath {
    pub fn from_config(config: &WarehouseConfig) -> Result<Self, LayoutError> {
        Ok(Self::from_bins(&config.bins()?))
    }

    /// `bins` in layout order (floors → zones → aisles → bays → shelves), as the layout
    /// expands them.
    pub fn from_bins(bins: &[BinSpec]) -> Self {
        // Position of each floor, zone, aisle (within its zone) and bay (within its aisle), in
        // the order the layout lists them.
        fn index(seen: &mut HashMap<String, usize>, key: String) -> usize {
            let next = seen.len();
            *seen.entry(key).or_insert(next)
        }
        let (mut floors, mut zones, mut aisles, mut bays, mut shelves) = Default::default();
        // Walk order: floor, zone, aisle, bay (signed for the aisle's direction), shelf.
        type WalkKey = (usize, usize, usize, i64, usize);
        let mut keyed: Vec<(WalkKey, &str)> = bins
            .iter()
            .map(|b| {
                let floor = index(&mut floors, b.floor.clone());
                let zone = index(&mut zones, format!("{}/{}", b.floor, b.zone));
                let aisle = index(&mut aisles, format!("{}/{}/{}", b.floor, b.zone, b.aisle));
                let bay = index(&mut bays, b.bay_id.clone()) as i64;
                let shelf = index(&mut shelves, format!("{}/{}", b.bay_id, b.shelf));
                // Odd-numbered aisles are walked the other way.
                let bay = if aisle % 2 == 1 { -bay } else { bay };
                ((floor, zone, aisle, bay, shelf), b.id.as_str())
            })
            .collect();
        keyed.sort();
        Self {
            sequence: keyed
                .into_iter()
                .enumerate()
                .map(|(i, (_, id))| (id.to_string(), i as i64))
                .collect(),
        }
    }

    /// Where a bin falls in the walk. Bins missing from the layout (removed since the stock was
    /// put there) go last, so they're still picked.
    pub fn sequence(&self, bin_id: &str) -> i64 {
        self.sequence.get(bin_id).copied().unwrap_or(i64::MAX)
    }

    pub fn len(&self) -> usize {
        self.sequence.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_path() -> (PickPath, Vec<BinSpec>) {
        let config = WarehouseConfig::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/warehouse.toml"
        )))
        .unwrap();
        let bins = config.bins().unwrap();
        (PickPath::from_bins(&bins), bins)
    }

    #[test]
    fn every_bin_has_a_unique_place() {
        let (path, bins) = repo_path();
        assert_eq!(path.len(), bins.len());
        let mut seen: Vec<i64> = bins.iter().map(|b| path.sequence(&b.id)).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), bins.len());
    }

    #[test]
    fn aisles_are_walked_in_an_s_shape() {
        let (path, bins) = repo_path();
        let first_zone = (&bins[0].floor, &bins[0].zone);
        let in_zone: Vec<&BinSpec> = bins
            .iter()
            .filter(|b| (&b.floor, &b.zone) == first_zone)
            .collect();
        let aisle = |n: usize| -> Vec<&BinSpec> {
            let mut names: Vec<&String> = in_zone.iter().map(|b| &b.aisle).collect();
            names.dedup();
            in_zone
                .iter()
                .copied()
                .filter(|b| &b.aisle == names[n])
                .collect()
        };
        let first_bay = |a: &[&BinSpec]| a.first().unwrap().bay.clone();
        let last_bay = |a: &[&BinSpec]| a.last().unwrap().bay.clone();
        fn by_walk<'a>(path: &PickPath, mut a: Vec<&'a BinSpec>) -> Vec<&'a BinSpec> {
            a.sort_by_key(|b| path.sequence(&b.id));
            a
        }

        // Aisle 0 goes up the bays; aisle 1 comes back down.
        let up = by_walk(&path, aisle(0));
        let down = by_walk(&path, aisle(1));
        assert!(first_bay(&up) < last_bay(&up));
        assert!(first_bay(&down) > last_bay(&down));
        // And aisle 1 starts right after aisle 0 ends.
        assert_eq!(
            path.sequence(&down[0].id),
            path.sequence(&up.last().unwrap().id) + 1
        );
    }

    #[test]
    fn unknown_bins_go_last() {
        let (path, _) = repo_path();
        assert_eq!(path.sequence("nowhere"), i64::MAX);
    }
}
