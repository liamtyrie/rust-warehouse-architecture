use common_events::orders::{Address, DeliveryService, LineServices};
use common_events::packing::Carrier;
use common_events::Sku;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

/// The dock door each carrier's trailers load at.
pub fn door(carrier: Carrier) -> &'static str {
    match carrier {
        Carrier::Amazon => "DOOR-01",
        Carrier::TwoPerson => "DOOR-02",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrailerStatus {
    Loading,
    Departed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepartureReason {
    Full,
    /// Its departure time came.
    Scheduled,
    /// Someone sent it early.
    Dispatched,
}

/// A carrier's trailer at its door. At most one per carrier is loading at a time (a unique
/// index); a new one is opened when the first package arrives after the last one left.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trailer {
    #[serde(rename = "_id")]
    pub trailer_id: String,
    pub carrier: Carrier,
    pub door: String,
    pub status: TrailerStatus,
    pub packages: u32,
    pub capacity: u32,
    pub weight_g: i64,
    pub opened_at: DateTime,
    pub departs_at: DateTime,
    pub departed_at: Option<DateTime>,
    pub departure_reason: Option<DepartureReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageStatus {
    Loaded,
    Shipped,
}

/// A labelled package on a trailer. `_id` is the package id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedPackage {
    #[serde(rename = "_id")]
    pub package_id: String,
    pub order_id: String,
    pub carrier: Carrier,
    pub tracking_number: String,
    pub carton: String,
    pub weight_g: i64,
    #[serde(default)]
    pub length_mm: u32,
    #[serde(default)]
    pub width_mm: u32,
    #[serde(default)]
    pub height_mm: u32,
    pub trailer_id: String,
    pub status: PackageStatus,
    pub loaded_at: DateTime,
    pub departed_at: Option<DateTime>,
    /// The products in it.
    #[serde(default)]
    pub skus: Vec<Sku>,
    /// What the two-person crew is to do on delivery, as the customer chose at checkout.
    #[serde(default)]
    pub services: Vec<DeliveryService>,
}

/// What the carrier needs to know about an order, kept from `OrderPlaced`: the delivery
/// services its customer chose, and where it's going. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderServices {
    #[serde(rename = "_id")]
    pub order_id: String,
    #[serde(default)]
    pub lines: Vec<LineServices>,
    #[serde(default)]
    pub address: Option<Address>,
}

impl OrderServices {
    /// The services for a package holding these products.
    pub fn for_skus(&self, skus: &[Sku]) -> Vec<DeliveryService> {
        let mut services: Vec<DeliveryService> = self
            .lines
            .iter()
            .filter(|l| skus.contains(&l.sku))
            .flat_map(|l| l.services.iter().copied())
            .collect();
        services.sort();
        services.dedup();
        services
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShipmentStatus {
    /// Some packages are still at the doors.
    Loading,
    Shipped,
}

/// An order's packages, from ship's point of view. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Shipment {
    #[serde(rename = "_id")]
    pub order_id: String,
    pub status: ShipmentStatus,
    pub packages: u32,
    pub packages_shipped: u32,
    pub correlation_id: String,
    pub packed_event_id: String,
    pub packed_at: DateTime,
    pub shipped_at: Option<DateTime>,
}
