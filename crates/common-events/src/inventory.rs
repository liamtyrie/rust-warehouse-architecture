use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

/// Why stock moved. Only `Stow` is produced today; the rest are reserved for the services that
/// will produce them (picking, cycle counts, damages...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MovementReason {
    Stow,
    Pick,
    Adjustment,
}

/// The on-hand quantity of a SKU changed in a bin.
///
/// `delta` is the change; `bin_on_hand` and `sku_on_hand` are the balances immediately after it,
/// as committed by the inventory service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockLevelChanged {
    pub movement_id: String,
    pub sku: u64,
    pub bin_id: String,
    pub delta: i64,
    pub bin_on_hand: i64,
    pub sku_on_hand: i64,
    pub reason: MovementReason,
    pub occurred_at: DateTime<Utc>,
}

impl DomainEvent for StockLevelChanged {
    const EVENT_TYPE: &'static str = "StockLevelChanged";
    const TOPIC: &'static str = topics::STOCK_LEVEL_CHANGED;

    fn aggregate_id(&self) -> String {
        self.sku.to_string()
    }

    /// Keyed by SKU so consumers see a SKU's balance changes in commit order.
    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}

/// Units of a line reserved in one bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinAllocation {
    pub bin_id: String,
    pub quantity: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllocatedLine {
    pub sku: u64,
    pub quantity: u32,
    /// Where the units will be picked from.
    pub bins: Vec<BinAllocation>,
}

/// Stock for every line of an order has been reserved, in specific bins.
///
/// Published on the same topic as [`OrderBackordered`], keyed by order, so a consumer sees an
/// order's backorder before its eventual allocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderAllocated {
    pub order_id: String,
    pub lines: Vec<AllocatedLine>,
    pub allocated_at: DateTime<Utc>,
}

impl DomainEvent for OrderAllocated {
    const EVENT_TYPE: &'static str = "OrderAllocated";
    const TOPIC: &'static str = topics::ORDER_ALLOCATIONS;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shortage {
    pub sku: u64,
    pub requested: u32,
    /// Units available to promise (on hand minus reserved) when the order was checked.
    pub available: i64,
}

/// Not enough stock to allocate the whole order. Nothing is reserved; inventory retries
/// automatically, oldest first, as stock for the short SKUs is stowed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBackordered {
    pub order_id: String,
    pub shortages: Vec<Shortage>,
    pub backordered_at: DateTime<Utc>,
}

impl DomainEvent for OrderBackordered {
    const EVENT_TYPE: &'static str = "OrderBackordered";
    const TOPIC: &'static str = topics::ORDER_ALLOCATIONS;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}
