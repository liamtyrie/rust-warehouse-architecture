use common_events::inventory::MovementReason;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

/// Stock of one SKU in one bin. `_id` is `"{sku}:{bin_id}"`.
#[derive(Debug, Serialize, Deserialize)]
pub struct BinStock {
    #[serde(rename = "_id")]
    pub id: String,
    pub sku: u64,
    pub bin_id: String,
    pub on_hand: i64,
    pub updated_at: DateTime,
}

impl BinStock {
    pub fn key(sku: u64, bin_id: &str) -> String {
        format!("{sku}:{bin_id}")
    }
}

/// Building-wide stock of one SKU. Kept alongside `BinStock` so "how many can we sell?" is a
/// single document read rather than an aggregation over every bin.
///
/// `reserved` will be increased by allocation when outbound orders exist; `on_hand - reserved`
/// is what's available to promise.
#[derive(Debug, Serialize, Deserialize)]
pub struct SkuStock {
    #[serde(rename = "_id")]
    pub sku: u64,
    pub on_hand: i64,
    pub reserved: i64,
    pub updated_at: DateTime,
}

/// An append-only record of every stock movement. The balances above can always be rebuilt
/// by replaying the ledger, which is what makes them auditable.
#[derive(Debug, Serialize, Deserialize)]
pub struct LedgerEntry {
    /// The id of the event that caused the movement, so each event moves stock at most once
    /// even without the inbox.
    #[serde(rename = "_id")]
    pub movement_id: String,
    pub sku: u64,
    pub bin_id: String,
    pub delta: i64,
    pub reason: MovementReason,
    pub bin_on_hand_after: i64,
    pub sku_on_hand_after: i64,
    pub correlation_id: String,
    pub occurred_at: DateTime,
}
