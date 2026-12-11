use common_events::orders::Address;
use common_events::Sku;
use std::collections::BTreeMap;

use common_events::inventory::{AllocatedLine, BinAllocation, Shortage};
use common_events::packing::Carrier;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

/// The order's lifecycle, in order. Events from different services arrive on different topics,
/// so they can be applied out of order: updates record their details regardless, but only ever
/// move the status forwards (see [`advance_to`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// Accepted; inventory hasn't answered yet.
    Placed,
    /// Not enough stock; inventory will allocate it when stock arrives.
    Backordered,
    /// Stock reserved in specific bins, ready to pick.
    Allocated,
    /// On a picker's pick list.
    Picking,
    /// Every unit in its tote, ready for pack.
    Picked,
    /// Packed and labelled, waiting at the dock.
    Packed,
    /// Every package has left on a trailer.
    Shipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderLine {
    pub sku: Sku,
    pub quantity: u32,
    /// The product's name when the order was placed.
    pub name: String,
    /// Installation and/or recycling by the two-person delivery crew (large appliances only).
    #[serde(default)]
    pub services: Vec<common_events::orders::DeliveryService>,
}

/// A customer order. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Order {
    #[serde(rename = "_id")]
    pub order_id: String,
    pub customer_id: String,
    pub status: OrderStatus,
    pub lines: Vec<OrderLine>,
    pub placed_at: DateTime,
    pub allocation: Option<Vec<AllocatedLine>>,
    pub allocated_at: Option<DateTime>,
    pub shortages: Option<Vec<Shortage>>,
    pub correlation_id: String,
    pub updated_at: DateTime,
    #[serde(default)]
    pub picker_id: Option<String>,
    #[serde(default)]
    pub tote_id: Option<String>,
    #[serde(default)]
    pub picked_at: Option<DateTime>,
    /// Every tote the order has been picked into.
    #[serde(default)]
    pub totes: Vec<String>,
    /// Units short at pick and reserved again, by replacement id.
    #[serde(default)]
    pub replacements: BTreeMap<String, OrderReplacement>,
    #[serde(default)]
    pub packages: Vec<OrderPackage>,
    #[serde(default)]
    pub packer_id: Option<String>,
    #[serde(default)]
    pub packed_at: Option<DateTime>,
    #[serde(default)]
    pub shipped_at: Option<DateTime>,
    #[serde(default)]
    pub delivery_address: Option<Address>,
}

/// A labelled package, and the trailer it left on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPackage {
    pub package_id: String,
    pub carton: String,
    pub carrier: Carrier,
    pub tracking_number: String,
    pub weight_g: u32,
    pub trailer_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplacementStatus {
    /// No stock anywhere yet.
    Backordered,
    Allocated,
}

/// Units of the order that were short at pick, and where they'll be picked from instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderReplacement {
    pub sku: Sku,
    pub quantity: u32,
    pub status: ReplacementStatus,
    pub bins: Option<Vec<BinAllocation>>,
    pub updated_at: DateTime,
}

/// Order's copy of the catalog: just enough to check a SKU exists and name it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductName {
    #[serde(rename = "_id")]
    pub sku: Sku,
    pub version: u64,
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
}

const LIFECYCLE: [&str; 7] = [
    "placed",
    "backordered",
    "allocated",
    "picking",
    "picked",
    "packed",
    "shipped",
];

/// An update-pipeline expression for `status`: `target` if the order is at an earlier stage,
/// otherwise unchanged. So a late `OrderAllocated` can't drag a picked order backwards, and an
/// early `OrderPicked` isn't lost.
pub fn advance_to(target: &str) -> mongodb::bson::Document {
    let position = LIFECYCLE
        .iter()
        .position(|s| *s == target)
        .expect("a lifecycle status");
    mongodb::bson::doc! {
        "$cond": [{ "$in": ["$status", &LIFECYCLE[..position]] }, target, "$status"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_matches_the_status_names() {
        let names: Vec<String> = [
            OrderStatus::Placed,
            OrderStatus::Backordered,
            OrderStatus::Allocated,
            OrderStatus::Picking,
            OrderStatus::Picked,
            OrderStatus::Packed,
            OrderStatus::Shipped,
        ]
        .iter()
        .map(|s| {
            serde_json::to_value(s)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
        assert_eq!(names, LIFECYCLE);
    }

    #[test]
    fn advancing_only_matches_earlier_stages() {
        let expr = advance_to("picking");
        let cond = expr.get_array("$cond").unwrap();
        let earlier = cond[0].as_document().unwrap().get_array("$in").unwrap()[1]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(earlier.len(), 3);
        assert_eq!(cond[1].as_str(), Some("picking"));
    }
}
