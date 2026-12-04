use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

/// Why stock moved. Only `Stow` is produced today; the rest are reserved for the services that
/// will produce them (picking, cycle counts, damages...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MovementReason {
    Stow,
    Pick,
    Adjustment,
}

/// The on-hand quantity of a SKU changed in a bin.
///
/// `delta` is the change; `bin_on_hand` and `sku_on_hand` are the balances immediately after it,
/// as committed by the inventory service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockLevelChanged {
    pub movement_id: String,
    pub sku: u64,
    pub bin_id: String,
    pub delta: i64,
    pub bin_on_hand: i64,
    pub sku_on_hand: i64,
    pub reason: MovementReason,
    pub occurred_at: DateTime<Utc>,
}

impl DomainEvent for StockLevelChanged {
    const EVENT_TYPE: &'static str = "StockLevelChanged";
    const TOPIC: &'static str = topics::STOCK_LEVEL_CHANGED;

    fn aggregate_id(&self) -> String {
        self.sku.to_string()
    }

    /// Keyed by SKU so consumers see a SKU's balance changes in commit order.
    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}
