//! Packing: picked items into labelled shipping packages.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

/// Who takes a package away. Chosen at pack, because the label printed there names it.
///
/// As at Amazon, almost everything goes through the company's own delivery network. Items too
/// big or heavy for one driver go to a specialist large-item partner, whose two-person crews
/// deliver them to the room of choice and can install them and take the old one away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Carrier {
    /// Amazon Logistics: anything a single driver can carry, from envelopes to 23 kg boxes.
    /// (Labels printed before the change named the old postal and parcel carriers.)
    #[serde(alias = "postal", alias = "parcel")]
    Amazon,
    /// The large-item partner's two-person crews: items over 23 kg or longer than 1 m.
    #[serde(alias = "freight")]
    TwoPerson,
}

impl Carrier {
    pub const ALL: [Carrier; 2] = [Carrier::Amazon, Carrier::TwoPerson];

    pub fn as_str(self) -> &'static str {
        match self {
            Carrier::Amazon => "amazon",
            Carrier::TwoPerson => "two_person",
        }
    }

    /// A single driver can't take this on their own: heavier than a one-person lift, or too
    /// long for a van shelf.
    pub fn needs_two_people(longest_side_mm: i64, weight_g: i64) -> bool {
        weight_g > 23_000 || longest_side_mm > 1_000
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackedItem {
    pub sku: Sku,
    pub quantity: u32,
}

/// One labelled package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub package_id: String,
    /// Carton code, e.g. `"C"`, or `"SIOC"` for an item shipped in its own container.
    pub carton: String,
    pub length_mm: u32,
    pub width_mm: u32,
    pub height_mm: u32,
    /// Items plus packaging.
    pub weight_g: u32,
    pub items: Vec<PackedItem>,
    pub fragile: bool,
    pub hazmat: bool,
    pub carrier: Carrier,
    pub tracking_number: String,
}

/// Every unit of an order is packed and labelled, ready for the dock.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPacked {
    pub order_id: String,
    pub packer_id: String,
    pub packages: Vec<Package>,
    pub packed_at: DateTime<Utc>,
}

impl DomainEvent for OrderPacked {
    const EVENT_TYPE: &'static str = "OrderPacked";
    const TOPIC: &'static str = topics::ORDER_PACKED;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}
