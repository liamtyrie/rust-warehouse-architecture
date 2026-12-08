use common_events::inventory::{AllocatedLine, Shortage};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// Accepted; inventory hasn't answered yet.
    Placed,
    /// Not enough stock; inventory will allocate it when stock arrives.
    Backordered,
    /// Stock reserved in specific bins, ready to pick.
    Allocated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderLine {
    pub sku: u64,
    pub quantity: u32,
    /// The product's name when the order was placed.
    pub name: String,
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
}

/// Order's copy of the catalog: just enough to check a SKU exists and name it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductName {
    #[serde(rename = "_id")]
    pub sku: u64,
    pub version: u64,
    pub name: String,
}
