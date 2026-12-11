use common_events::orders::{Address, DeliveryService};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinehaulStatus {
    /// On the road from the building to the hub.
    InTransit,
    Arrived,
}

/// A trailer of large items on its way from the building to the hub. `_id` is the trailer id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Linehaul {
    #[serde(rename = "_id")]
    pub trailer_id: String,
    pub door: String,
    pub packages: u32,
    pub status: LinehaulStatus,
    pub departed_at: DateTime,
    pub arrived_at: Option<DateTime>,
    /// Parcels that arrived with no usable address.
    #[serde(default)]
    pub exceptions: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParcelStatus {
    InTransit,
    /// At the hub, waiting for a route.
    AtDepot,
    /// On a van's planned route; the van hasn't left yet.
    Planned,
    OutForDelivery,
    Delivered,
    /// Needs a person: no address, a postcode outside the areas, or too many failed attempts.
    Exception,
}

impl ParcelStatus {
    pub const ALL: [ParcelStatus; 6] = [
        ParcelStatus::InTransit,
        ParcelStatus::AtDepot,
        ParcelStatus::Planned,
        ParcelStatus::OutForDelivery,
        ParcelStatus::Delivered,
        ParcelStatus::Exception,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ParcelStatus::InTransit => "in_transit",
            ParcelStatus::AtDepot => "at_depot",
            ParcelStatus::Planned => "planned",
            ParcelStatus::OutForDelivery => "out_for_delivery",
            ParcelStatus::Delivered => "delivered",
            ParcelStatus::Exception => "exception",
        }
    }
}

/// One line of a parcel's tracking history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scan {
    pub at: DateTime,
    pub status: ParcelStatus,
    pub note: String,
}

/// A large item, from the trailer manifest to the customer's door. `_id` is the package id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Parcel {
    #[serde(rename = "_id")]
    pub package_id: String,
    pub order_id: String,
    pub tracking_number: String,
    pub trailer_id: String,
    pub carton: String,
    pub length_mm: u32,
    pub width_mm: u32,
    pub height_mm: u32,
    pub weight_g: u32,
    pub services: Vec<DeliveryService>,
    pub address: Option<Address>,
    /// The van whose area the postcode is in, and the area's name.
    pub van: Option<String>,
    pub area: Option<String>,
    pub status: ParcelStatus,
    pub attempts: u32,
    pub route_id: Option<String>,
    /// Its stop number on that route.
    pub stop: Option<u32>,
    /// When it reached the hub; the planner takes the oldest first. Kept after a failed
    /// attempt, so a redelivery goes ahead of newer parcels.
    pub waiting_since: Option<DateTime>,
    /// Unloaded at the hub. A parcel on tonight's trunk can be planned onto a route before it
    /// gets there, but the van can't leave without it.
    #[serde(default)]
    pub at_hub: bool,
    /// The day it's booked for, "YYYY-MM-DD", and the window the customer was given.
    #[serde(default)]
    pub delivery_date: Option<String>,
    #[serde(default)]
    pub window_start: Option<DateTime>,
    #[serde(default)]
    pub window_end: Option<DateTime>,
    pub delivered_at: Option<DateTime>,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub recycled: bool,
    /// Why it's in exception, or why the last attempt failed.
    pub note: Option<String>,
    pub history: Vec<Scan>,
    pub updated_at: DateTime,
}

impl Parcel {
    pub fn volume_m3(&self) -> f64 {
        f64::from(self.length_mm) * f64::from(self.width_mm) * f64::from(self.height_mm) / 1e9
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteStatus {
    Planned,
    /// The crew is out on it.
    Out,
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopStatus {
    Pending,
    Delivered,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stop {
    /// 1, 2, 3...: the order the crew visits in, which customers see.
    pub seq: u32,
    pub address: Address,
    /// The area the address is in: another van's when this van took its overflow.
    #[serde(default)]
    pub area: Option<String>,
    pub lat: f64,
    pub lon: f64,
    pub orders: Vec<String>,
    pub packages: Vec<String>,
    pub tracking_numbers: Vec<String>,
    pub services: Vec<DeliveryService>,
    pub leg_km: f64,
    pub drive_mins: f64,
    pub service_mins: f64,
    /// When the plan has the crew arriving, and the window the customer was given.
    #[serde(default)]
    pub eta: Option<DateTime>,
    #[serde(default)]
    pub window_start: Option<DateTime>,
    #[serde(default)]
    pub window_end: Option<DateTime>,
    pub status: StopStatus,
    pub completed_at: Option<DateTime>,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub recycled: bool,
    pub reason: Option<String>,
}

/// A van's day: its stops in order. `_id` is the route id. A van has one route a day (a
/// unique index): the crew goes out once, and comes back when every stop is done.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Route {
    #[serde(rename = "_id")]
    pub route_id: String,
    pub van: String,
    pub area: String,
    /// The day it's for, "YYYY-MM-DD" (local).
    #[serde(default)]
    pub delivery_date: String,
    /// When the crew should leave the hub to reach stop 1 at the first-drop time.
    #[serde(default)]
    pub depart_at: Option<DateTime>,
    pub status: RouteStatus,
    /// True until it's complete.
    pub active: bool,
    pub crew: Option<String>,
    pub stops: Vec<Stop>,
    pub distance_km: f64,
    pub return_km: f64,
    pub planned_mins: f64,
    pub volume_m3: f64,
    pub weight_kg: f64,
    pub planned_at: DateTime,
    pub started_at: Option<DateTime>,
    pub completed_at: Option<DateTime>,
}

impl Route {
    /// The stop the crew is heading to (or at) next.
    pub fn next_stop(&self) -> Option<&Stop> {
        self.stops.iter().find(|s| s.status == StopStatus::Pending)
    }

    pub fn done(&self) -> usize {
        self.stops
            .iter()
            .filter(|s| s.status != StopStatus::Pending)
            .count()
    }

    /// Planned minutes until the crew reaches stop `seq`, from where they are now: the drive
    /// and work at every pending stop before it, plus the drive to it. Taken at the plan's
    /// pace, so it's independent of any simulated clock.
    pub fn minutes_until(&self, seq: u32) -> Option<f64> {
        let target = self.stops.iter().find(|s| s.seq == seq)?;
        if target.status != StopStatus::Pending {
            return None;
        }
        let before: f64 = self
            .stops
            .iter()
            .filter(|s| s.seq < seq && s.status == StopStatus::Pending)
            .map(|s| s.drive_mins + s.service_mins)
            .sum();
        Some(before + target.drive_mins)
    }
}
