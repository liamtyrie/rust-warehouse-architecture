use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

/// One line of the simulated delivery manifest.
#[derive(Debug, Deserialize)]
pub struct CsvRow {
    pub shipment_id: u64,
    pub product_id: u64,
    pub quantity: u32,
}

/// The inbound service's record of a scan at the dock. This is the business state that the
/// `ItemsReceived` event describes; both are written in the same transaction.
#[derive(Debug, Serialize, Deserialize)]
pub struct Receipt {
    #[serde(rename = "_id")]
    pub receipt_id: String,
    pub shipment_id: u64,
    pub sku: u64,
    /// Every unit scanned, including any damaged.
    pub quantity: u32,
    /// Units found damaged and sent to Problem Solve.
    #[serde(default)]
    pub damaged: u32,
    pub received_by: u64,
    pub received_at: DateTime,
}
