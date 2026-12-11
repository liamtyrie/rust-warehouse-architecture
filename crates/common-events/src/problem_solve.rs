//! Problem Solve: where stock goes when it can't carry on through the normal flow (damaged on
//! arrival, nowhere to put it...). A person looks at each case and decides what happens next.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

/// Which station sent the stock to Problem Solve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemSource {
    Receive,
    Stow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemReason {
    /// Damaged on arrival: found when the carton was opened at receive.
    Damaged,
    /// Bins that could take it exist, but they're full right now.
    NoSpace,
    /// No location in the building could ever take it (too big, too heavy, wrong temperature,
    /// hazmat with no cage...).
    NoCompatibleLocation,
    /// Stow has no catalog record for it (no size or weight), so it can't choose a bin.
    UnknownProduct,
}

/// Units of a SKU have been taken to Problem Solve instead of continuing through the flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProblemReported {
    /// The case id.
    pub problem_id: String,
    pub source: ProblemSource,
    pub reason: ProblemReason,
    /// Human-readable specifics, e.g. why no location fits.
    pub detail: String,
    pub receipt_id: String,
    pub sku: Sku,
    pub quantity: u32,
    pub reported_at: DateTime<Utc>,
}

impl DomainEvent for ProblemReported {
    const EVENT_TYPE: &'static str = "ProblemReported";
    const TOPIC: &'static str = topics::PROBLEM_REPORTED;

    fn aggregate_id(&self) -> String {
        self.problem_id.clone()
    }

    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}

/// What a problem solver decided to do with a case's stock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Back to stow (e.g. space has been freed, or it wasn't really damaged).
    Restow,
    /// Sent back to the supplier, usually charged back to them.
    ReturnToVendor,
    /// Sold off cheaply as damaged / clearance stock.
    Liquidate,
    Donate,
    Dispose,
}

impl Resolution {
    /// Whether the stock goes back into the building's flow (rather than leaving it).
    pub fn returns_to_stock(self) -> bool {
        matches!(self, Resolution::Restow)
    }
}

/// A case has been closed. For [`Resolution::Restow`] the units go back to stow; otherwise
/// they leave the building.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProblemResolved {
    pub problem_id: String,
    pub resolution: Resolution,
    pub receipt_id: String,
    pub sku: Sku,
    pub quantity: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub resolved_at: DateTime<Utc>,
}

impl DomainEvent for ProblemResolved {
    const EVENT_TYPE: &'static str = "ProblemResolved";
    const TOPIC: &'static str = topics::PROBLEM_RESOLVED;

    fn aggregate_id(&self) -> String {
        self.problem_id.clone()
    }

    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}
