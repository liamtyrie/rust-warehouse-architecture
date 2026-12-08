//! Shipping: packages loaded onto carriers' trailers, which leave the building.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::orders::{Address, DeliveryService};
use crate::packing::Carrier;
use crate::{topics, DomainEvent};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShippedPackage {
    pub package_id: String,
    pub tracking_number: String,
    pub carrier: Carrier,
    pub trailer_id: String,
    pub departed_at: DateTime<Utc>,
}

/// The last of an order's packages has left the building.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderShipped {
    pub order_id: String,
    pub packages: Vec<ShippedPackage>,
    pub shipped_at: DateTime<Utc>,
}

impl DomainEvent for OrderShipped {
    const EVENT_TYPE: &'static str = "OrderShipped";
    const TOPIC: &'static str = topics::ORDER_SHIPPED;

    fn aggregate_id(&self) -> String {
        self.order_id.clone()
    }

    fn partition_key(&self) -> String {
        self.order_id.clone()
    }
}

/// One package on a departing trailer, as its manifest lists it for the carrier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestPackage {
    pub package_id: String,
    pub order_id: String,
    pub tracking_number: String,
    pub carton: String,
    pub length_mm: u32,
    pub width_mm: u32,
    pub height_mm: u32,
    pub weight_g: u32,
    /// What the carrier is to do on delivery (two-person deliveries).
    pub services: Vec<DeliveryService>,
    /// Absent for orders placed before addresses were taken.
    pub address: Option<Address>,
}

/// A trailer has left the building, with its manifest: what the carrier now has to deliver.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrailerDeparted {
    pub trailer_id: String,
    pub carrier: Carrier,
    pub door: String,
    pub packages: Vec<ManifestPackage>,
    pub departed_at: DateTime<Utc>,
}

impl DomainEvent for TrailerDeparted {
    const EVENT_TYPE: &'static str = "TrailerDeparted";
    const TOPIC: &'static str = topics::TRAILER_DEPARTED;

    fn aggregate_id(&self) -> String {
        self.trailer_id.clone()
    }

    fn partition_key(&self) -> String {
        self.trailer_id.clone()
    }
}
