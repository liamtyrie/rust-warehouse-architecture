use common_events::icqa::CountReason;
use common_events::Sku;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountStatus {
    Open,
    /// A counter has it.
    Assigned,
    Completed,
}

/// Count one SKU in one bin. `_id` is the count id.
///
/// There's at most one unfinished count per bin + SKU: later shorts in the same place join it
/// (`shorts`, `units_short`). `open` is set until it's completed, for the unique index that
/// enforces that.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountTask {
    #[serde(rename = "_id")]
    pub count_id: String,
    pub sku: Sku,
    pub bin_id: String,
    pub reason: CountReason,
    pub status: CountStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    pub shorts: u32,
    pub units_short: u32,
    pub created_at: DateTime,
    /// The flow of the short that raised it, and its event.
    pub correlation_id: String,
    pub raised_by_event_id: String,
    pub counter_id: Option<String>,
    pub assigned_at: Option<DateTime>,
    pub counted: Option<u32>,
    pub counted_at: Option<DateTime>,
    /// Inventory's books when it applied the count, and the correction it made.
    pub books_before: Option<i64>,
    pub variance: Option<i64>,
    pub adjusted_at: Option<DateTime>,
}
