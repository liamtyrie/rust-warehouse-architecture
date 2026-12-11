//! Customer orders.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderLine {
    pub sku: Sku,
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
    pub sku: Sku,
    pub services: Vec<DeliveryService>,
}

/// Where an order is delivered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: String,
    pub line1: String,
    pub town: String,
    /// UK postcode, e.g. `TS5 6AB`. Its outward part (`TS5`) is the postcode district.
    pub postcode: String,
}

impl Address {
    /// The postcode district (outward code), upper-case: `"ts5 6ab"` → `"TS5"`.
    pub fn district(&self) -> String {
        let postcode = self.postcode.trim().to_uppercase();
        match postcode.split_whitespace().next() {
            Some(outward) if postcode.contains(' ') => outward.to_string(),
            // No space: the inward code is always the last three characters.
            _ => postcode
                .get(..postcode.len().saturating_sub(3))
                .unwrap_or_default()
                .to_string(),
        }
    }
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
    /// Absent on orders from before addresses were taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_address: Option<Address>,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn at(postcode: &str) -> Address {
        Address {
            name: "A".into(),
            line1: "1 Road".into(),
            town: "T".into(),
            postcode: postcode.into(),
        }
    }

    #[test]
    fn postcode_districts() {
        assert_eq!(at("TS5 6AB").district(), "TS5");
        assert_eq!(at(" ts17 9xy ").district(), "TS17");
        assert_eq!(at("NE16AB").district(), "NE1");
        assert_eq!(at("DL36AB").district(), "DL3");
    }
}
