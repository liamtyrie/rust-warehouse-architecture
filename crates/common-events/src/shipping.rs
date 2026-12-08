//! Shipping: packages loaded onto carriers' trailers, which leave the building.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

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
