//! Customer orders.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderLine {
    pub sku: u64,
    pub quantity: u32,
}

/// A customer has placed an order (checkout succeeded).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPlaced {
    pub order_id: String,
    pub customer_id: String,
    /// One line per SKU.
    pub lines: Vec<OrderLine>,
    pub placed_at: DateTime<Utc>,
}

impl DomainEvent for OrderPlaced {
    const EVENT_TYPE: &'static str = "OrderPlaced";
    const TOPIC: &'static str = topics::ORDER_PLACED;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}
