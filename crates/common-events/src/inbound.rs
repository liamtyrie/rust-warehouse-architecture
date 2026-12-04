use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

/// Stock has been physically received and scanned at a dock door.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemsReceived {
    pub receipt_id: String,
    pub shipment_id: u64,
    pub sku: u64,
    pub quantity: u32,
    /// Id of the associate who scanned the items.
    pub received_by: u64,
    pub received_at: DateTime<Utc>,
}

impl DomainEvent for ItemsReceived {
    const EVENT_TYPE: &'static str = "ItemsReceived";
    const TOPIC: &'static str = topics::ITEMS_RECEIVED;

    fn aggregate_id(&self) -> String {
        self.receipt_id.clone()
    }

    /// Keyed by SKU. Stow handles each receipt independently, so there's no need to keep a
    /// whole shipment on one partition (a big delivery would then pin all the work to a single
    /// consumer); SKU spreads the load and still keeps each product's receipts in order.
    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}
