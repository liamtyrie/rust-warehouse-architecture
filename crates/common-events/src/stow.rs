use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

/// Units of a SKU have been put away into a storage bin and are now pickable.
///
/// A single receipt can produce several of these if it was split across bins.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemStowed {
    pub stow_id: String,
    pub receipt_id: String,
    pub sku: Sku,
    pub quantity: u32,
    pub bin_id: String,
    pub stowed_at: DateTime<Utc>,
}

impl DomainEvent for ItemStowed {
    const EVENT_TYPE: &'static str = "ItemStowed";
    const TOPIC: &'static str = topics::ITEM_STOWED;

    fn aggregate_id(&self) -> String {
        self.stow_id.clone()
    }

    /// Keyed by SKU so a future inventory service sees every movement of a SKU in order.
    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}
