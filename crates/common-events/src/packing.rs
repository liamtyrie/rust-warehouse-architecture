//! Packing: picked items into labelled shipping packages.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

/// Who takes a package away. Chosen at pack, because the label printed there names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Carrier {
    /// Small and light: envelopes and small boxes up to 2 kg, no dangerous goods.
    Postal,
    /// Everything else up to a one-person lift.
    Parcel,
    /// Heavy or oversized.
    Freight,
}

impl Carrier {
    pub const ALL: [Carrier; 3] = [Carrier::Postal, Carrier::Parcel, Carrier::Freight];

    pub fn as_str(self) -> &'static str {
        match self {
            Carrier::Postal => "postal",
            Carrier::Parcel => "parcel",
            Carrier::Freight => "freight",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackedItem {
    pub sku: u64,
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
