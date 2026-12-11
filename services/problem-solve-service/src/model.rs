use common_events::problem_solve::{ProblemReason, ProblemSource, Resolution};
use common_events::Sku;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseStatus {
    Open,
    Resolved,
}

/// Stock at Problem Solve, waiting for (or having had) a decision. `_id` is the problem id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Case {
    #[serde(rename = "_id")]
    pub problem_id: String,
    pub status: CaseStatus,
    pub source: ProblemSource,
    pub reason: ProblemReason,
    pub detail: String,
    pub receipt_id: String,
    pub sku: Sku,
    pub quantity: u32,
    pub reported_at: DateTime,
    /// The `ProblemReported` event, and the flow it belongs to, so the resolution event can
    /// be traced back to the original delivery.
    pub reported_event_id: String,
    pub correlation_id: String,
    pub resolution: Option<Resolution>,
    pub notes: Option<String>,
    pub resolved_at: Option<DateTime>,
    /// Set on a case created by resolving only part of another: the open case it was split
    /// from. The original stays open with the remaining units.
    #[serde(default)]
    pub split_from: Option<String>,
}
