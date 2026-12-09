//! The partner's hub: trailers arriving, the daily route plan, and crews out on their routes.
//!
//! Each operation runs in one MongoDB transaction (retried on write conflicts), so a parcel's
//! status always matches the route it's on: planning claims only parcels still at the hub,
//! and a van has one active route at a time (a unique index).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use common_events::orders::DeliveryService;
use common_events::shipping::TrailerDeparted;
use common_outbox::{is_duplicate_key, Outbox, OutboxError, UnitOfWork};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::options::ReturnDocument;
use mongodb::Collection;

use crate::config::DeliveryConfig;
use crate::model::{
    Linehaul, LinehaulStatus, Parcel, ParcelStatus, Route, RouteStatus, Scan, Stop, StopStatus,
};
use crate::planner::{self, HoldReason, ParcelIn};

#[derive(Debug)]
pub enum HubError {
    NotFound(String),
    /// The request doesn't fit the current state (e.g. that stop isn't next).
    Conflict(String),
    Invalid(String),
    Store(OutboxError),
}

impl HubError {
    fn is_transient(&self) -> bool {
        matches!(self, HubError::Store(e) if e.is_transient())
    }
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubError::NotFound(m) | HubError::Conflict(m) | HubError::Invalid(m) => f.write_str(m),
            HubError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl From<OutboxError> for HubError {
    fn from(e: OutboxError) -> Self {
        HubError::Store(e)
    }
}

impl From<mongodb::error::Error> for HubError {
    fn from(e: mongodb::error::Error) -> Self {
        HubError::Store(e.into())
    }
}

impl From<mongodb::bson::ser::Error> for HubError {
    fn from(e: mongodb::bson::ser::Error) -> Self {
        HubError::Store(mongodb::error::Error::from(e).into())
    }
}

/// Run `$body` (which uses `$uow`) in a transaction: commit on `Ok`, abort on `Err`, and start
/// again from the top on a transient error.
macro_rules! transaction {
    ($outbox:expr, |$uow:ident| $body:expr) => {{
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            let result = async {
                let mut $uow = $outbox.begin().await?;
                match $body {
                    Ok(value) => {
                        $uow.commit().await?;
                        Ok(value)
                    }
                    Err(e) => {
                        $uow.abort().await;
                        Err(e)
                    }
                }
            }
            .await;
            match result {
                Err(e) if HubError::is_transient(&e) && attempt < 8 => {
                    tokio::time::sleep(Duration::from_millis(20 * u64::from(attempt))).await
                }
                other => break other,
            }
        }
    }};
}

/// What the crew reports at a stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Delivered,
    Failed,
}

#[derive(Debug)]
pub struct StopReport {
    pub outcome: Outcome,
    pub installed: bool,
    pub recycled: bool,
    pub reason: Option<String>,
}

pub struct PlanResult {
    pub routes: Vec<Route>,
    pub held: Vec<(String, HoldReason)>,
}

#[derive(Clone)]
pub struct Hub {
    pub outbox: Outbox,
    pub config: Arc<DeliveryConfig>,
    pub linehaul: Collection<Linehaul>,
    pub parcels: Collection<Parcel>,
    pub routes: Collection<Route>,
}

fn route_id() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("RT-{}", &id[..6])
}

fn scan(status: ParcelStatus, note: impl Into<String>) -> Result<mongodb::bson::Bson, HubError> {
    Ok(to_bson(&Scan {
        at: DateTime::now(),
        status,
        note: note.into(),
    })?)
}

impl Hub {
    pub fn new(outbox: Outbox, config: DeliveryConfig) -> Self {
        let db = outbox.database();
        Self {
            linehaul: db.collection("linehaul"),
            parcels: db.collection("parcels"),
            routes: db.collection("routes"),
            config: Arc::new(config),
            outbox,
        }
    }

    /// A trailer has left the building for the hub: book it and its parcels in.
    pub async fn take_manifest(
        &self,
        uow: &mut UnitOfWork,
        manifest: &TrailerDeparted,
    ) -> Result<(), HubError> {
        let departed_at = DateTime::from_millis(manifest.departed_at.timestamp_millis());
        if self
            .linehaul
            .find_one(doc! { "_id": &manifest.trailer_id })
            .session(uow.session())
            .await?
            .is_some()
        {
            return Ok(());
        }
        self.linehaul
            .insert_one(Linehaul {
                trailer_id: manifest.trailer_id.clone(),
                door: manifest.door.clone(),
                packages: manifest.packages.len() as u32,
                status: LinehaulStatus::InTransit,
                departed_at,
                arrived_at: None,
                exceptions: 0,
            })
            .session(uow.session())
            .await?;
        if manifest.packages.is_empty() {
            return Ok(());
        }
        let parcels: Vec<Parcel> = manifest
            .packages
            .iter()
            .map(|p| {
                let located = p
                    .address
                    .as_ref()
                    .and_then(|a| self.config.locate(&a.district()));
                Parcel {
                    package_id: p.package_id.clone(),
                    order_id: p.order_id.clone(),
                    tracking_number: p.tracking_number.clone(),
                    trailer_id: manifest.trailer_id.clone(),
                    carton: p.carton.clone(),
                    length_mm: p.length_mm,
                    width_mm: p.width_mm,
                    height_mm: p.height_mm,
                    weight_g: p.weight_g,
                    services: p.services.clone(),
                    address: p.address.clone(),
                    van: located.map(|(a, _)| a.van.clone()),
                    area: located.map(|(a, _)| a.name.clone()),
                    status: ParcelStatus::InTransit,
                    attempts: 0,
                    route_id: None,
                    stop: None,
                    waiting_since: None,
                    delivered_at: None,
                    installed: false,
                    recycled: false,
                    note: None,
                    history: vec![Scan {
                        at: departed_at,
                        status: ParcelStatus::InTransit,
                        note: format!(
                            "Left the fulfilment centre on trailer {}",
                            manifest.trailer_id
                        ),
                    }],
                    updated_at: DateTime::now(),
                }
            })
            .collect();
        self.parcels
            .insert_many(parcels)
            .session(uow.session())
            .await?;
        Ok(())
    }

    /// A linehaul trailer has reached the hub and been unloaded. Parcels with an address in
    /// one of the areas wait for a route; the rest go to exceptions.
    pub async fn arrive(&self, trailer_id: &str) -> Result<Linehaul, HubError> {
        transaction!(self.outbox, |uow| self.arrive_in(&mut uow, trailer_id).await)
    }

    async fn arrive_in(&self, uow: &mut UnitOfWork, trailer_id: &str) -> Result<Linehaul, HubError> {
        let now = DateTime::now();
        let Some(_) = self
            .linehaul
            .find_one_and_update(
                doc! { "_id": trailer_id, "status": "in_transit" },
                doc! { "$set": { "status": "arrived", "arrived_at": now } },
            )
            .session(uow.session())
            .await?
        else {
            return Err(
                match self
                    .linehaul
                    .find_one(doc! { "_id": trailer_id })
                    .session(uow.session())
                    .await?
                {
                    Some(_) => HubError::Conflict(format!("{trailer_id} has already arrived")),
                    None => HubError::NotFound(format!("no trailer {trailer_id} on its way")),
                },
            );
        };
        let arrived = format!("Arrived at {}", self.config.depot.name);
        self.parcels
            .update_many(
                doc! { "trailer_id": trailer_id, "status": "in_transit", "van": { "$ne": null } },
                doc! {
                    "$set": { "status": "at_depot", "waiting_since": now, "updated_at": now },
                    "$push": { "history": scan(ParcelStatus::AtDepot, &arrived)? },
                },
            )
            .session(uow.session())
            .await?;
        let mut exceptions = 0;
        for (filter, note) in [
            (doc! { "address": null }, "no delivery address on the order"),
            (doc! {}, "postcode outside the delivery areas"),
        ] {
            let mut filter = filter;
            filter.insert("trailer_id", trailer_id);
            filter.insert("status", "in_transit");
            exceptions += self
                .parcels
                .update_many(
                    filter,
                    doc! {
                        "$set": { "status": "exception", "note": note, "updated_at": now },
                        "$push": { "history": scan(ParcelStatus::Exception, format!("{arrived}: {note}"))? },
                    },
                )
                .session(uow.session())
                .await?
                .modified_count;
        }
        let linehaul = self
            .linehaul
            .find_one_and_update(
                doc! { "_id": trailer_id },
                doc! { "$set": { "exceptions": exceptions as i64 } },
            )
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
            .ok_or_else(|| HubError::NotFound(trailer_id.to_string()))?;
        tracing::info!(
            trailer_id,
            parcels = linehaul.packages,
            exceptions,
            "Linehaul arrived at the hub"
        );
        Ok(linehaul)
    }

    /// Plan today's routes for every van that's free, from the parcels waiting at the hub.
    pub async fn plan(&self) -> Result<PlanResult, HubError> {
        let result = transaction!(self.outbox, |uow| self.plan_in(&mut uow).await);
        if let Ok(plan) = &result {
            tracing::info!(
                routes = plan.routes.len(),
                stops = plan.routes.iter().map(|r| r.stops.len()).sum::<usize>(),
                held = plan.held.len(),
                "Routes planned"
            );
        }
        result
    }

    async fn plan_in(&self, uow: &mut UnitOfWork) -> Result<PlanResult, HubError> {
        let busy: HashSet<String> = self
            .routes
            .find(doc! { "active": true })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .map(|r| r.van)
            .collect();
        let waiting: Vec<Parcel> = self
            .parcels
            .find(doc! { "status": "at_depot" })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        let input: Vec<ParcelIn> = waiting
            .iter()
            .filter_map(|p| {
                Some(ParcelIn {
                    package_id: p.package_id.clone(),
                    order_id: p.order_id.clone(),
                    tracking_number: p.tracking_number.clone(),
                    address: p.address.clone()?,
                    volume_m3: p.volume_m3(),
                    weight_kg: f64::from(p.weight_g) / 1000.0,
                    services: p.services.clone(),
                    waiting_since: p
                        .waiting_since
                        .unwrap_or(p.updated_at)
                        .timestamp_millis(),
                })
            })
            .collect();
        let plan = planner::plan(&self.config, input, &busy);

        let now = DateTime::now();
        let mut routes = Vec::with_capacity(plan.routes.len());
        for planned in plan.routes {
            let route = Route {
                route_id: route_id(),
                van: planned.van,
                area: planned.area,
                status: RouteStatus::Planned,
                active: true,
                crew: None,
                stops: planned
                    .stops
                    .into_iter()
                    .zip(1..)
                    .map(|(s, seq)| Stop {
                        seq,
                        address: s.address,
                        area: Some(s.area),
                        lat: s.point.lat,
                        lon: s.point.lon,
                        orders: s.orders,
                        packages: s.packages,
                        tracking_numbers: s.tracking_numbers,
                        services: s.services,
                        leg_km: s.leg_km,
                        drive_mins: s.drive_mins,
                        service_mins: s.service_mins,
                        status: StopStatus::Pending,
                        completed_at: None,
                        installed: false,
                        recycled: false,
                        reason: None,
                    })
                    .collect(),
                distance_km: planned.distance_km,
                return_km: planned.return_km,
                planned_mins: planned.planned_mins,
                volume_m3: planned.volume_m3,
                weight_kg: planned.weight_kg,
                planned_at: now,
                started_at: None,
                completed_at: None,
            };
            if let Err(e) = self
                .routes
                .insert_one(&route)
                .session(uow.session())
                .await
            {
                return Err(if is_duplicate_key(&e) {
                    HubError::Conflict(format!("{} already has a route", route.van))
                } else {
                    e.into()
                });
            }
            let total = route.stops.len();
            for stop in &route.stops {
                let claimed = self
                    .parcels
                    .update_many(
                        doc! { "_id": { "$in": &stop.packages }, "status": "at_depot" },
                        doc! {
                            "$set": {
                                "status": "planned",
                                "route_id": &route.route_id,
                                "stop": i64::from(stop.seq),
                                "note": null,
                                "updated_at": now,
                            },
                            "$push": { "history": scan(
                                ParcelStatus::Planned,
                                format!("On {}'s route: stop {} of {total}", route.van, stop.seq),
                            )? },
                        },
                    )
                    .session(uow.session())
                    .await?
                    .modified_count;
                if claimed != stop.packages.len() as u64 {
                    return Err(HubError::Conflict(
                        "parcels changed while planning; plan again".into(),
                    ));
                }
            }
            routes.push(route);
        }

        let mut by_reason: HashMap<HoldReason, Vec<&str>> = HashMap::new();
        for (id, reason) in &plan.held {
            by_reason.entry(*reason).or_default().push(id);
        }
        for (reason, ids) in by_reason {
            let note = match reason {
                HoldReason::VanBusy => "held: the area's van already has a route",
                HoldReason::VanFull => "held: the van was full, next run",
                HoldReason::TooBig => "held: too big or heavy for a van",
                HoldReason::UnknownArea => "held: postcode outside the delivery areas",
            };
            self.parcels
                .update_many(
                    doc! { "_id": { "$in": ids }, "status": "at_depot" },
                    doc! { "$set": { "note": note } },
                )
                .session(uow.session())
                .await?;
        }
        Ok(PlanResult {
            routes,
            held: plan.held,
        })
    }

    /// The crew loads the van and sets off.
    pub async fn start(&self, route_id: &str, crew: &str) -> Result<Route, HubError> {
        let crew = crew.trim();
        if crew.is_empty() || crew.len() > 40 {
            return Err(HubError::Invalid("crew must be 1 to 40 characters".into()));
        }
        transaction!(self.outbox, |uow| self
            .start_in(&mut uow, route_id, crew)
            .await)
    }

    async fn start_in(
        &self,
        uow: &mut UnitOfWork,
        route_id: &str,
        crew: &str,
    ) -> Result<Route, HubError> {
        let now = DateTime::now();
        let Some(route) = self
            .routes
            .find_one_and_update(
                doc! { "_id": route_id, "status": "planned" },
                doc! { "$set": { "status": "out", "crew": crew, "started_at": now } },
            )
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
        else {
            return Err(self.route_missing(uow, route_id, "has already left").await);
        };
        self.parcels
            .update_many(
                doc! { "route_id": route_id, "status": "planned" },
                doc! {
                    "$set": { "status": "out_for_delivery", "updated_at": now },
                    "$push": { "history": scan(
                        ParcelStatus::OutForDelivery,
                        format!("Out for delivery with {}", route.van),
                    )? },
                },
            )
            .session(uow.session())
            .await?;
        tracing::info!(route_id, van = route.van, crew, stops = route.stops.len(), "Route started");
        Ok(route)
    }

    async fn route_missing(&self, uow: &mut UnitOfWork, route_id: &str, why: &str) -> HubError {
        match self
            .routes
            .find_one(doc! { "_id": route_id })
            .session(uow.session())
            .await
        {
            Ok(Some(_)) => HubError::Conflict(format!("route {route_id} {why}")),
            Ok(None) => HubError::NotFound(format!("no route {route_id}")),
            Err(e) => e.into(),
        }
    }

    /// The crew is done at a stop: delivered (with any fitting and recycling done), or not.
    /// Stops are worked in order, so only the next pending stop can be completed.
    pub async fn complete_stop(
        &self,
        route_id: &str,
        seq: u32,
        report: StopReport,
    ) -> Result<Route, HubError> {
        if report.outcome == Outcome::Failed && (report.installed || report.recycled) {
            return Err(HubError::Invalid(
                "nothing is installed or recycled on a failed delivery".into(),
            ));
        }
        let reason = report
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| r.chars().take(200).collect::<String>());
        transaction!(self.outbox, |uow| self
            .complete_in(&mut uow, route_id, seq, &report, reason.clone())
            .await)
    }

    async fn complete_in(
        &self,
        uow: &mut UnitOfWork,
        route_id: &str,
        seq: u32,
        report: &StopReport,
        reason: Option<String>,
    ) -> Result<Route, HubError> {
        let route = self
            .routes
            .find_one(doc! { "_id": route_id })
            .session(uow.session())
            .await?
            .ok_or_else(|| HubError::NotFound(format!("no route {route_id}")))?;
        if route.status != RouteStatus::Out {
            return Err(HubError::Conflict(format!(
                "route {route_id} is {}",
                if route.status == RouteStatus::Planned {
                    "not out yet"
                } else {
                    "complete"
                }
            )));
        }
        let next = route
            .next_stop()
            .ok_or_else(|| HubError::Conflict("every stop is done".into()))?;
        if next.seq != seq {
            return Err(HubError::Conflict(format!(
                "stop {} is next, not stop {seq}",
                next.seq
            )));
        }
        let wants = |s: DeliveryService| next.services.contains(&s);
        if report.installed && !wants(DeliveryService::Installation) {
            return Err(HubError::Invalid("no installation was ordered at this stop".into()));
        }
        if report.recycled && !wants(DeliveryService::Recycling) {
            return Err(HubError::Invalid("no recycling was ordered at this stop".into()));
        }
        let delivered = report.outcome == Outcome::Delivered;
        let last = route.done() + 1 == route.stops.len();
        let index = (seq - 1) as usize;
        let now = DateTime::now();
        let field = |name: &str| format!("stops.{index}.{name}");
        let mut set = Document::new();
        set.insert(field("status"), if delivered { "delivered" } else { "failed" });
        set.insert(field("completed_at"), now);
        set.insert(field("installed"), report.installed);
        set.insert(field("recycled"), report.recycled);
        set.insert(field("reason"), reason.clone());
        if last {
            set.insert("status", "complete");
            set.insert("active", false);
            set.insert("completed_at", now);
        }
        let updated = self
            .routes
            .find_one_and_update(
                doc! { "_id": route_id, "status": "out", field("status"): "pending" },
                doc! { "$set": set },
            )
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
            .ok_or_else(|| HubError::Conflict("the route changed; try again".into()))?;

        let parcels: Vec<Parcel> = self
            .parcels
            .find(doc! { "_id": { "$in": &next.packages }, "route_id": route_id })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        for parcel in parcels {
            let update = if delivered {
                let installed =
                    report.installed && parcel.services.contains(&DeliveryService::Installation);
                let recycled =
                    report.recycled && parcel.services.contains(&DeliveryService::Recycling);
                let mut note = format!("Delivered by {}", route.van);
                if installed {
                    note.push_str(", installed");
                }
                if recycled {
                    note.push_str(", old appliance taken for recycling");
                }
                doc! {
                    "$set": {
                        "status": "delivered",
                        "delivered_at": now,
                        "installed": installed,
                        "recycled": recycled,
                        "note": reason.clone(),
                        "updated_at": now,
                    },
                    "$inc": { "attempts": 1 },
                    "$push": { "history": scan(ParcelStatus::Delivered, note)? },
                }
            } else {
                let why = reason.clone().unwrap_or_else(|| "no one home".into());
                let attempts = parcel.attempts + 1;
                let max = self.config.timing.max_attempts;
                let (status, note) = if attempts >= max {
                    (
                        ParcelStatus::Exception,
                        format!("attempt {attempts} of {max} failed ({why}); returning to sender"),
                    )
                } else {
                    (
                        ParcelStatus::AtDepot,
                        format!("attempt {attempts} of {max} failed ({why}); back at the hub"),
                    )
                };
                // `waiting_since` is kept, so a failed parcel keeps its place in the queue
                // rather than going behind everything that arrived since.
                doc! {
                    "$set": {
                        "status": status.as_str(),
                        "route_id": null,
                        "stop": null,
                        "note": &note,
                        "updated_at": now,
                    },
                    "$inc": { "attempts": 1 },
                    "$push": { "history": scan(status, format!("Delivery {note}"))? },
                }
            };
            self.parcels
                .update_one(doc! { "_id": &parcel.package_id }, update)
                .session(uow.session())
                .await?;
        }
        if last {
            tracing::info!(route_id, van = route.van, stops = route.stops.len(), "Route complete");
        }
        Ok(updated)
    }
}
