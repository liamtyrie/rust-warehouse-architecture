//! Picking: taking allocated stock out of its bins and into an order's tote.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent};

/// A picker took units of a SKU out of a bin and put them in an order's tote.
///
/// The units were reserved for this order by allocation, so this both lowers the stock in the
/// bin and releases the reservation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemPicked {
    pub pick_id: String,
    pub pick_list_id: String,
    pub order_id: String,
    pub sku: u64,
    pub bin_id: String,
    pub quantity: u32,
    pub tote_id: String,
    pub picker_id: String,
    pub picked_at: DateTime<Utc>,
}

impl DomainEvent for ItemPicked {
    const EVENT_TYPE: &'static str = "ItemPicked";
    const TOPIC: &'static str = topics::ITEM_PICKED;

    fn aggregate_id(&self) -> String {
        self.pick_id.clone()
    }

    /// By order, so an order's picks are consumed in the order they happened.
    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}

/// An order has been given to a picker, on a pick list, with a tote of its own.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPickingStarted {
    pub order_id: String,
    pub pick_list_id: String,
    pub picker_id: String,
    pub tote_id: String,
    pub started_at: DateTime<Utc>,
}

impl DomainEvent for OrderPickingStarted {
    const EVENT_TYPE: &'static str = "OrderPickingStarted";
    const TOPIC: &'static str = topics::ORDER_PICKING;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}

/// Every unit of the order is in its tote, ready for pack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPicked {
    pub order_id: String,
    pub pick_list_id: String,
    pub picker_id: String,
    pub tote_id: String,
    pub units: u32,
    pub picked_at: DateTime<Utc>,
}

impl DomainEvent for OrderPicked {
    const EVENT_TYPE: &'static str = "OrderPicked";
    const TOPIC: &'static str = topics::ORDER_PICKING;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}
