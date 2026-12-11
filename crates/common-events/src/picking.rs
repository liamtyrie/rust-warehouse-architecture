//! Picking: taking allocated stock out of its bins and into an order's tote.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

/// A picker took units of a SKU out of a bin and put them in an order's tote.
///
/// The units were reserved for this order by allocation, so this both lowers the stock in the
/// bin and releases the reservation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemPicked {
    pub pick_id: String,
    pub pick_list_id: String,
    pub order_id: String,
    pub sku: Sku,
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
    /// The tote the last unit went into.
    pub tote_id: String,
    /// Units in totes.
    pub units: u32,
    pub picked_at: DateTime<Utc>,
    /// Every tote holding part of the order: more than one if a short pick was re-picked
    /// later.
    #[serde(default)]
    pub totes: Vec<String>,
    /// What's in which tote, for pack.
    #[serde(default)]
    pub items: Vec<ToteItem>,
}

/// Units of a SKU in one of an order's totes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToteItem {
    pub sku: Sku,
    pub quantity: u32,
    pub tote_id: String,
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

/// A picker found fewer units in a bin than the pick asked for. They picked what they found
/// (`found`, also published as `ItemPicked` if non-zero); the rest are missing.
///
/// Inventory releases the missing units' reservation and re-reserves them elsewhere for the
/// order; ICQA counts the bin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickShorted {
    /// Also the id of the replacement that inventory reserves for the missing units.
    pub short_id: String,
    pub pick_id: String,
    pub pick_list_id: String,
    pub order_id: String,
    pub sku: Sku,
    pub bin_id: String,
    pub expected: u32,
    pub found: u32,
    pub tote_id: String,
    pub picker_id: String,
    pub reported_at: DateTime<Utc>,
}

impl PickShorted {
    pub fn missing(&self) -> u32 {
        self.expected.saturating_sub(self.found)
    }
}

impl DomainEvent for PickShorted {
    const EVENT_TYPE: &'static str = "PickShorted";
    const TOPIC: &'static str = topics::PICK_EXCEPTIONS;

    fn aggregate_id(&self) -> String {
        self.short_id.clone()
    }

    /// By bin: ICQA folds shorts in the same bin into one count.
    fn partition_key(&self) -> String {
        self.bin_id.clone()
    }
}
