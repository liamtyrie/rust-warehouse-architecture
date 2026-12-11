use common_events::Sku;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Waiting for its order to be put on a pick list.
    Pending,
    Assigned,
    Picked,
    /// The bin held fewer than `quantity`; `found` were picked.
    Short,
}

/// Units of one SKU to take from one bin for one order. `_id` is `"{order}:{sku}:{bin}"`, or
/// `"{replacement}:{bin}"` for a task re-picking units that were short elsewhere.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickTask {
    #[serde(rename = "_id")]
    pub task_id: String,
    pub order_id: String,
    pub sku: Sku,
    pub bin_id: String,
    pub quantity: u32,
    pub status: TaskStatus,
    /// Position on the pick path.
    pub sequence: i64,
    pub pick_list_id: Option<String>,
    pub tote_id: Option<String>,
    pub picker_id: Option<String>,
    pub picked_at: Option<DateTime>,
    /// Units actually picked, on a short pick.
    #[serde(default)]
    pub found: Option<u32>,
    #[serde(default)]
    pub replacement_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// Has tasks to pick, not on a pick list.
    Waiting,
    Picking,
    /// Everything assigned so far is done, but a short pick hasn't been reserved again yet.
    Short,
    Picked,
}

/// An allocated order, from picking's point of view. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickOrder {
    #[serde(rename = "_id")]
    pub order_id: String,
    pub status: OrderStatus,
    /// Tasks, including replacements, and how many are closed (picked or short).
    pub tasks: u32,
    pub tasks_picked: u32,
    /// Units to pick, including replacements.
    pub units: u32,
    /// Units in totes.
    #[serde(default)]
    pub units_picked: u32,
    #[serde(default)]
    pub units_short: u32,
    /// Short picks that inventory hasn't reserved again yet. The order isn't done until 0.
    #[serde(default)]
    pub pending_replacements: u32,
    /// A pending replacement has no stock anywhere.
    #[serde(default)]
    pub awaiting_stock: bool,
    /// Every tote the order has been picked into.
    #[serde(default)]
    pub totes: Vec<String>,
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
    #[serde(default)]
    pub units_short: u32,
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
    /// Closed tasks, picked or short.
    pub tasks_picked: u32,
    #[serde(default)]
    pub tasks_short: u32,
    pub units_total: u32,
    pub units_picked: u32,
    #[serde(default)]
    pub units_short: u32,
    pub created_at: DateTime,
    pub completed_at: Option<DateTime>,
    pub last_activity_at: DateTime,
}
