//! ICQA (Inventory Control and Quality Assurance): checking that the books match the shelves.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountReason {
    /// A picker found fewer units in the bin than the books said.
    ShortPick,
}

/// A bin + SKU needs counting. Inventory holds the bin (allocates nothing new from it) until
/// the count comes back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountRequested {
    pub count_id: String,
    pub sku: Sku,
    pub bin_id: String,
    pub reason: CountReason,
    pub requested_at: DateTime<Utc>,
}

impl DomainEvent for CountRequested {
    const EVENT_TYPE: &'static str = "CountRequested";
    const TOPIC: &'static str = topics::BIN_COUNTS;

    fn aggregate_id(&self) -> String {
        self.count_id.clone()
    }

    /// By bin, so a bin's hold and its count are applied in order.
    fn partition_key(&self) -> String {
        self.bin_id.clone()
    }
}

/// Someone counted a SKU in a bin. The count is the truth: inventory corrects its books to it
/// and releases the bin's hold.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinCounted {
    pub count_id: String,
    pub sku: Sku,
    pub bin_id: String,
    pub counted: u32,
    pub counter_id: String,
    pub counted_at: DateTime<Utc>,
}

impl DomainEvent for BinCounted {
    const EVENT_TYPE: &'static str = "BinCounted";
    const TOPIC: &'static str = topics::BIN_COUNTS;

    fn aggregate_id(&self) -> String {
        self.count_id.clone()
    }

    fn partition_key(&self) -> String {
        self.bin_id.clone()
    }
}
