use common_events::Sku;
use std::collections::HashMap;

use common_events::catalog::{Dimensions, ProductDetailsChanged, Temperature};
use common_layout::BinSpec;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

/// A storage location: its static spec (from the site layout) plus what's in it right now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bin {
    #[serde(rename = "_id")]
    pub id: String,
    /// Copied from the layout config. Compared on start-up to detect config changes.
    pub spec: BinSpec,
    pub used_volume_mm3: i64,
    pub used_weight_g: i64,
    /// Distinct SKUs currently in the bin (enforces single-SKU locations such as pallets).
    pub skus: Vec<Sku>,
    /// Units of each SKU in the bin, keyed by SKU (as a string: MongoDB field names). Tells a
    /// pick when it has taken the last unit of a SKU, so the SKU can leave `skus`.
    #[serde(default)]
    pub contents: HashMap<String, i64>,
    /// Space each SKU's units took when they were stowed, keyed like `contents`. A pick gives
    /// back its share of this, not the product's current size, so a catalog change to a
    /// product's dimensions can't make the bin's totals drift.
    #[serde(default)]
    pub space: HashMap<String, Footprint>,
    /// False once the bin is removed from the layout. Inactive bins are never chosen for stow.
    pub active: bool,
}

impl Bin {
    pub fn from_spec(spec: &BinSpec) -> Self {
        Self {
            id: spec.id.clone(),
            spec: spec.clone(),
            used_volume_mm3: 0,
            used_weight_g: 0,
            skus: Vec::new(),
            contents: HashMap::new(),
            space: HashMap::new(),
            active: true,
        }
    }

    /// How many more units of `item` fit, by volume and by weight.
    pub fn units_that_fit(&self, item: &Item) -> i64 {
        let by_volume = (self.spec.usable_volume_mm3 - self.used_volume_mm3) / item.volume_mm3;
        let by_weight = (self.spec.max_weight_g - self.used_weight_g) / item.weight_g;
        by_volume.min(by_weight).max(0)
    }
}

/// Volume and weight taken up in a bin by one SKU's units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Footprint {
    pub volume_mm3: i64,
    pub weight_g: i64,
}

impl Footprint {
    /// The share of this footprint that `units` of `held` units take up. Taking the last units
    /// gives back everything, so rounding never leaves space behind.
    pub fn share(self, units: i64, held: i64) -> Self {
        if held <= 0 || units >= held {
            return self;
        }
        Self {
            volume_mm3: self.volume_mm3 * units / held,
            weight_g: self.weight_g * units / held,
        }
    }
}

/// Load tracking for a racking bay that has a structural weight limit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bay {
    #[serde(rename = "_id")]
    pub id: String,
    pub max_weight_g: i64,
    pub used_weight_g: i64,
}

/// Stow's local copy of a product, maintained from `ProductDetailsChanged` events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductReplica {
    #[serde(rename = "_id")]
    pub sku: Sku,
    pub version: u64,
    pub name: String,
    pub dimensions: Dimensions,
    pub weight_g: u32,
    pub temperature: Temperature,
    pub hazmat_class: Option<String>,
    pub fragile: bool,
}

impl From<ProductDetailsChanged> for ProductReplica {
    fn from(p: ProductDetailsChanged) -> Self {
        Self {
            sku: p.sku,
            version: p.version,
            name: p.name,
            dimensions: p.dimensions,
            weight_g: p.weight_g,
            temperature: p.temperature,
            hazmat_class: p.hazmat_class,
            fragile: p.fragile,
        }
    }
}

/// What stow needs to know about one unit of a product to place it.
#[derive(Debug, Clone)]
pub struct Item {
    pub sku: Sku,
    pub dimensions_sorted_mm: [i64; 3],
    pub volume_mm3: i64,
    pub weight_g: i64,
    pub temperature: Temperature,
    pub hazmat: bool,
    /// Too big or heavy for one person: may use large-item-only locations.
    pub large: bool,
}

impl From<&ProductReplica> for Item {
    fn from(p: &ProductReplica) -> Self {
        Self {
            sku: p.sku,
            dimensions_sorted_mm: p.dimensions.sorted_desc(),
            volume_mm3: p.dimensions.volume_mm3().max(1),
            weight_g: i64::from(p.weight_g).max(1),
            temperature: p.temperature,
            hazmat: p.hazmat_class.is_some(),
            large: common_events::packing::Carrier::needs_two_people(
                p.dimensions.sorted_desc()[0],
                i64::from(p.weight_g),
            ),
        }
    }
}

/// A put-away: some quantity of a SKU placed into a bin.
#[derive(Debug, Serialize, Deserialize)]
pub struct StowedItem {
    #[serde(rename = "_id")]
    pub stow_id: String,
    pub receipt_id: String,
    pub sku: Sku,
    pub quantity: u32,
    pub bin_id: String,
    pub stowed_at: DateTime,
    pub correlation_id: String,
    /// Who stowed it and from which tote (absent on put-aways from before stowers).
    #[serde(default)]
    pub stower_id: Option<String>,
    #[serde(default)]
    pub tote_id: Option<String>,
}

/// Where a tote's contents came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToteSource {
    /// Filled by a receiver from cases off the dock.
    Receive,
    /// Units Problem Solve sent back to stow.
    Restow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToteStatus {
    /// Waiting for a stower.
    Waiting,
    /// A stower has it.
    Stowing,
    /// Empty: everything stowed, or taken to Problem Solve.
    Done,
}

/// One receipt's units in a tote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToteItem {
    pub sku: Sku,
    pub receipt_id: String,
    /// Units that went into the tote.
    pub received: u32,
    /// Units still in the tote.
    pub remaining: u32,
    pub stowed: u32,
    /// Units taken to Problem Solve because no bin could take them.
    pub to_problem_solve: u32,
    /// Of the event that put them in the tote, so the put-away traces back to it.
    pub correlation_id: String,
    pub event_id: String,
}

/// Where the stower should put the next units. The bin space is reserved when it's suggested,
/// so two stowers are never sent to the same last bit of room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Suggestion {
    pub sku: Sku,
    pub receipt_id: String,
    pub bin_id: String,
    pub quantity: u32,
}

/// Units the stower has to take to Problem Solve instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToteProblem {
    pub problem_id: String,
    pub sku: Sku,
    pub quantity: u32,
    pub reason: common_events::problem_solve::ProblemReason,
    pub detail: String,
}

/// One trip of a tote through stow: filled at receive, emptied into bins by a stower. Physical
/// totes are reused, so the same `tote_id` has a new trip each time it's filled again; at most
/// one trip per tote is open.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StowTote {
    #[serde(rename = "_id")]
    pub trip_id: String,
    pub tote_id: String,
    /// True until the tote is empty.
    pub open: bool,
    pub status: ToteStatus,
    pub source: ToteSource,
    pub items: Vec<ToteItem>,
    pub stower_id: Option<String>,
    pub suggestion: Option<Suggestion>,
    #[serde(default)]
    pub problems: Vec<ToteProblem>,
    pub created_at: DateTime,
    pub claimed_at: Option<DateTime>,
    pub completed_at: Option<DateTime>,
}

impl StowTote {
    pub fn units(&self) -> u32 {
        self.items.iter().map(|i| i.received).sum()
    }

    pub fn remaining(&self) -> u32 {
        self.items.iter().map(|i| i.remaining).sum()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use common_layout::LocationKind;

    pub(crate) fn bin(usable_volume_mm3: i64, max_weight_g: i64) -> Bin {
        Bin::from_spec(&BinSpec {
            id: "B".into(),
            floor: "1".into(),
            zone: "z".into(),
            aisle: "A".into(),
            bay: "1".into(),
            shelf: "A".into(),
            bay_id: "1/z/A/1".into(),
            location_type: "t".into(),
            kind: LocationKind::ShelfBin,
            dimensions_sorted_mm: [600, 450, 300],
            usable_volume_mm3,
            max_weight_g,
            mixed_sku: true,
            temperature: Temperature::Ambient,
            hazmat_allowed: false,
            golden_zone: false,
            bay_max_weight_g: None,
            large_items_only: false,
        })
    }

    fn item(volume_mm3: i64, weight_g: i64) -> Item {
        Item {
            sku: Sku::example(1),
            dimensions_sorted_mm: [10, 10, 10],
            volume_mm3,
            weight_g,
            temperature: Temperature::Ambient,
            hazmat: false,
            large: false,
        }
    }

    #[test]
    fn volume_or_weight_whichever_runs_out_first() {
        // Room for 10 by volume, 4 by weight.
        assert_eq!(bin(1_000, 2_000).units_that_fit(&item(100, 500)), 4);
        // Room for 10 by volume, 40 by weight.
        assert_eq!(bin(1_000, 20_000).units_that_fit(&item(100, 500)), 10);
    }

    #[test]
    fn accounts_for_what_is_already_there_and_never_goes_negative() {
        let mut b = bin(1_000, 20_000);
        b.used_volume_mm3 = 750;
        assert_eq!(b.units_that_fit(&item(100, 1)), 2);
        b.used_volume_mm3 = 1_200; // over capacity after a layout change
        assert_eq!(b.units_that_fit(&item(100, 1)), 0);
    }

    #[test]
    fn picks_give_back_their_share_of_the_stowed_space() {
        let stowed = Footprint {
            volume_mm3: 1_000,
            weight_g: 300,
        };
        // 3 of 10 units: 30% of what was stowed, whatever the catalog now says.
        assert_eq!(
            stowed.share(3, 10),
            Footprint {
                volume_mm3: 300,
                weight_g: 90
            }
        );
        // The last units take everything with them, rounding and all.
        assert_eq!(stowed.share(3, 3), stowed);
        assert_eq!(stowed.share(5, 3), stowed);
    }
}
