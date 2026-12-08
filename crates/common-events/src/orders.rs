//! Customer orders.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderLine {
    pub sku: u64,
    pub quantity: u32,
}

/// Extras the two-person delivery crew does at the customer's home. Offered only on large
/// appliances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryService {
    /// Connect it up and check it works (plumb in a washing machine, say).
    Installation,
    /// Take the old appliance away for recycling (as UK WEEE rules require retailers to offer).
    Recycling,
}

/// The delivery services a customer chose for one line of the order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineServices {
    pub sku: u64,
    pub services: Vec<DeliveryService>,
}

/// A customer has placed an order (checkout succeeded).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPlaced {
    pub order_id: String,
    pub customer_id: String,
    /// One line per SKU.
    pub lines: Vec<OrderLine>,
    pub placed_at: DateTime<Utc>,
    /// Lines with delivery services, if any (kept apart from `lines`, which only stock cares
    /// about).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<LineServices>,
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
