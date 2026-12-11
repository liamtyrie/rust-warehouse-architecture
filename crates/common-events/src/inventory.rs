use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

/// Why stock moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MovementReason {
    Stow,
    Pick,
    /// A correction to the books from a count.
    Adjustment,
}

/// The on-hand quantity of a SKU changed in a bin.
///
/// `delta` is the change; `bin_on_hand` and `sku_on_hand` are the balances immediately after it,
/// as committed by the inventory service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockLevelChanged {
    pub movement_id: String,
    pub sku: Sku,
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
    pub sku: Sku,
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
    pub sku: Sku,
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

/// Units of an order that were short at pick have been reserved again, in other bins.
///
/// On the allocations topic, keyed by order, after the order's own `OrderAllocated`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplacementAllocated {
    /// The `short_id` of the short pick being replaced.
    pub replacement_id: String,
    pub order_id: String,
    pub sku: Sku,
    pub quantity: u32,
    pub bins: Vec<BinAllocation>,
    pub allocated_at: DateTime<Utc>,
}

impl DomainEvent for ReplacementAllocated {
    const EVENT_TYPE: &'static str = "ReplacementAllocated";
    const TOPIC: &'static str = topics::ORDER_ALLOCATIONS;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}

/// No stock to replace a short pick yet. Retried, ahead of new orders, as stock arrives.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplacementBackordered {
    pub replacement_id: String,
    pub order_id: String,
    pub sku: Sku,
    pub quantity: u32,
    /// Units that could be reserved when it was checked.
    pub available: i64,
    pub backordered_at: DateTime<Utc>,
}

impl DomainEvent for ReplacementBackordered {
    const EVENT_TYPE: &'static str = "ReplacementBackordered";
    const TOPIC: &'static str = topics::ORDER_ALLOCATIONS;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}

/// Inventory corrected a bin's books to a count. `delta` (counted - books_before) may be 0: a
/// count that matched is still worth knowing about.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockAdjusted {
    pub count_id: String,
    pub sku: Sku,
    pub bin_id: String,
    pub books_before: i64,
    pub counted: i64,
    pub delta: i64,
    pub adjusted_at: DateTime<Utc>,
}

impl DomainEvent for StockAdjusted {
    const EVENT_TYPE: &'static str = "StockAdjusted";
    const TOPIC: &'static str = topics::STOCK_ADJUSTMENTS;

    fn aggregate_id(&self) -> String {
        self.count_id.clone()
    }

    fn partition_key(&self) -> String {
        self.bin_id.clone()
    }
}
