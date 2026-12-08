use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Waiting for its order to be put on a pick list.
    Pending,
    Assigned,
    Picked,
}

/// Units of one SKU to take from one bin for one order. `_id` is `"{order}:{sku}:{bin}"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickTask {
    #[serde(rename = "_id")]
    pub task_id: String,
    pub order_id: String,
    pub sku: u64,
    pub bin_id: String,
    pub quantity: u32,
    pub status: TaskStatus,
    /// Position on the pick path.
    pub sequence: i64,
    pub pick_list_id: Option<String>,
    pub tote_id: Option<String>,
    pub picker_id: Option<String>,
    pub picked_at: Option<DateTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// Allocated, not yet on a pick list.
    Waiting,
    Picking,
    Picked,
}

/// An allocated order, from picking's point of view. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickOrder {
    #[serde(rename = "_id")]
    pub order_id: String,
    pub status: OrderStatus,
    pub tasks: u32,
    pub tasks_picked: u32,
    pub units: u32,
    pub allocated_at: DateTime,
    /// The order's flow, and the `OrderAllocated` event, for tracing picks back.
    pub correlation_id: String,
    pub allocated_event_id: String,
    pub pick_list_id: Option<String>,
    pub tote_id: Option<String>,
    pub picker_id: Option<String>,
    pub picked_at: Option<DateTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListStatus {
    Active,
    Completed,
}

/// One order on a pick list, with the tote its items go into.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListOrder {
    pub order_id: String,
    pub tote_id: String,
    pub tasks: u32,
    pub tasks_picked: u32,
    pub units: u32,
}

/// A picker's round: several whole orders, one tote each on the cart, picked in one walk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickList {
    #[serde(rename = "_id")]
    pub pick_list_id: String,
    pub picker_id: String,
    pub status: ListStatus,
    pub orders: Vec<ListOrder>,
    pub tasks_total: u32,
    pub tasks_picked: u32,
    pub units_total: u32,
    pub units_picked: u32,
    pub created_at: DateTime,
    pub completed_at: Option<DateTime>,
    pub last_activity_at: DateTime,
}
