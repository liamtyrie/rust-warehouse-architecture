//! The partner's hub: trailers arriving, the nightly route plan, and crews out on their routes.
//!
//! The trunk leaves the building in the evening; at the schedule's `plan_at` the hub plans the
//! next day's routes from its manifest and what's already at the hub, and gives each customer a
//! delivery window. The trailer is unloaded overnight; in the morning each crew loads its van
//! and sets off to reach stop 1 at the first-drop time, once every parcel for it is in.
//!
//! Each operation runs in one MongoDB transaction (retried on write conflicts), so a parcel's
//! status always matches the route it's on: planning claims only parcels not on a route yet,
//! and a van has one route a day (a unique index).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as Minutes, NaiveDate, NaiveTime, Timelike, Utc};
use common_events::orders::DeliveryService;
use common_events::shipping::TrailerDeparted;
use common_outbox::{is_duplicate_key, Outbox, OutboxError, UnitOfWork};
use common_runtime::site_time::{at_local, day_label, local_date, local_time};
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
    /// The day planned for, "YYYY-MM-DD".
    pub delivery_date: String,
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
    /// One per day planned (`_id` "YYYY-MM-DD"): when, and what came of it.
    pub plans: Collection<Document>,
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
            plans: db.collection("plans"),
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
                    waiting_since: Some(departed_at),
                    at_hub: false,
                    delivery_date: None,
                    window_start: None,
                    window_end: None,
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

    /// A linehaul trailer has reached the hub and been unloaded. Parcels already planned onto a
    /// route stay on it; others with an address in one of the areas wait for a route; the rest
    /// go to exceptions.
    pub async fn arrive(&self, trailer_id: &str) -> Result<Linehaul, HubError> {
        transaction!(self.outbox, |uow| self
            .arrive_in(&mut uow, trailer_id)
            .await)
    }

    async fn arrive_in(
        &self,
        uow: &mut UnitOfWork,
        trailer_id: &str,
    ) -> Result<Linehaul, HubError> {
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
                doc! { "trailer_id": trailer_id, "status": "planned" },
                doc! {
                    "$set": { "at_hub": true, "updated_at": now },
                    "$push": { "history": scan(ParcelStatus::Planned, &arrived)? },
                },
            )
            .session(uow.session())
            .await?;
        self.parcels
            .update_many(
                doc! { "trailer_id": trailer_id, "status": "in_transit", "van": { "$ne": null } },
                doc! {
                    "$set": { "status": "at_depot", "at_hub": true, "updated_at": now },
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
                        "$set": { "status": "exception", "at_hub": true, "note": note, "updated_at": now },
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

    /// The day a plan made now is for: tomorrow, unless it's before today's first drop (when
    /// today's routes can still be planned, or re-planned before they leave).
    pub fn default_plan_date(&self) -> NaiveDate {
        let now = Utc::now();
        let today = local_date(now);
        if local_time(now) < self.config.schedule.first_drop_time() {
            today
        } else {
            today + Minutes::days(1)
        }
    }

    /// Plan a day's routes from the parcels at the hub and on their way to it. Routes for that
    /// day that haven't left yet are planned again with everything else; a van whose route
    /// has left is busy.
    pub async fn plan(&self, date: NaiveDate) -> Result<PlanResult, HubError> {
        let today = local_date(Utc::now());
        if date < today || date > today + Minutes::days(7) {
            return Err(HubError::Invalid(format!(
                "routes can be planned from today to a week ahead, not {date}"
            )));
        }
        let result = transaction!(self.outbox, |uow| self.plan_in(&mut uow, date).await);
        if let Ok(plan) = &result {
            tracing::info!(
                delivery_date = plan.delivery_date,
                routes = plan.routes.len(),
                stops = plan.routes.iter().map(|r| r.stops.len()).sum::<usize>(),
                held = plan.held.len(),
                "Routes planned"
            );
        }
        result
    }

    /// Plan at the schedule's time each evening, for the next day. If the service was down
    /// then, it plans when it's back, as long as that's before the first drop. Safe to run in
    /// several replicas: whichever plans a day first records it, and the rest see that.
    pub async fn run_schedule(&self, shutdown: &tokio_util::sync::CancellationToken) {
        let schedule = &self.config.schedule;
        loop {
            let now = Utc::now();
            let (today, time) = (local_date(now), local_time(now));
            let due = if time >= schedule.plan_time() {
                Some(today + Minutes::days(1))
            } else if time < schedule.first_drop_time() {
                Some(today)
            } else {
                None
            };
            if let Some(date) = due {
                match self.plan_due(date, date > today).await {
                    Ok(Some(why)) => {
                        if let Err(e) = self.plan(date).await {
                            tracing::warn!(delivery_date = %date, "Scheduled plan failed: {e}");
                        } else {
                            tracing::info!(delivery_date = %date, "{why}");
                        }
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!("Couldn't check the plans: {e}"),
                }
            }
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    }

    /// Whether the schedule should plan `date` now, and why. Each day is planned once; but in
    /// the evening (`evening`: planning for tomorrow), parcels that reached the hub's books
    /// after that plan (a manifest held up on its way, a trailer that filled and left late)
    /// get the day planned again, rather than waiting a day for nothing.
    async fn plan_due(
        &self,
        date: NaiveDate,
        evening: bool,
    ) -> Result<Option<&'static str>, HubError> {
        let Some(plan) = self
            .plans
            .find_one(doc! { "_id": date.to_string() })
            .await?
        else {
            return Ok(Some("Scheduled plan"));
        };
        if !evening {
            return Ok(None);
        }
        let Ok(planned_at) = plan.get_datetime("planned_at") else {
            return Ok(None);
        };
        let late = self
            .parcels
            .count_documents(doc! {
                "status": { "$in": ["in_transit", "at_depot"] },
                "van": { "$ne": null },
                "waiting_since": { "$gt": planned_at },
            })
            .await?;
        Ok((late > 0).then_some("Re-planned for parcels that arrived after the plan"))
    }

    /// Take parcels off routes that haven't left, back to the hub (or on their way to it) for
    /// another plan, and delete the routes. `note` goes in the parcels' history.
    async fn release_routes(
        &self,
        uow: &mut UnitOfWork,
        route_ids: &[&String],
        note: Option<&str>,
    ) -> Result<(), HubError> {
        if route_ids.is_empty() {
            return Ok(());
        }
        for (filter, status) in [
            (doc! { "at_hub": true }, ParcelStatus::AtDepot),
            (doc! {}, ParcelStatus::InTransit),
        ] {
            let mut filter = filter;
            filter.insert("route_id", doc! { "$in": route_ids });
            filter.insert("status", "planned");
            let mut update = doc! { "$set": {
                "status": status.as_str(),
                "route_id": null,
                "stop": null,
                "delivery_date": null,
                "window_start": null,
                "window_end": null,
                "updated_at": DateTime::now(),
            } };
            if let Some(note) = note {
                update.insert("$push", doc! { "history": scan(status, note)? });
            }
            self.parcels
                .update_many(filter, update)
                .session(uow.session())
                .await?;
        }
        self.routes
            .delete_many(doc! { "_id": { "$in": route_ids } })
            .session(uow.session())
            .await?;
        Ok(())
    }

    async fn plan_in(&self, uow: &mut UnitOfWork, date: NaiveDate) -> Result<PlanResult, HubError> {
        let day = date.to_string();
        let existing: Vec<Route> = self
            .routes
            .find(doc! { "delivery_date": &day })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        let busy: HashSet<String> = existing
            .iter()
            .filter(|r| r.status != RouteStatus::Planned)
            .map(|r| r.van.clone())
            .collect();
        let replanned: Vec<&String> = existing
            .iter()
            .filter(|r| r.status == RouteStatus::Planned)
            .map(|r| &r.route_id)
            .collect();
        self.release_routes(uow, &replanned, None).await?;
        // Routes for an earlier day that never left (their parcels never all reached the hub,
        // or no crew took them): their parcels go back into the pool for this plan.
        let today = local_date(Utc::now()).to_string();
        let stale: Vec<Route> = self
            .routes
            .find(doc! { "status": "planned", "delivery_date": { "$lt": &today, "$ne": "" } })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        for route in &stale {
            tracing::warn!(
                route_id = route.route_id,
                van = route.van,
                delivery_date = route.delivery_date,
                "Route never went out; its parcels go on this plan"
            );
            let note = format!(
                "{}'s route for {} didn't go out; back for the next plan",
                route.van, route.delivery_date
            );
            self.release_routes(uow, &[&route.route_id], Some(&note))
                .await?;
        }
        let waiting: Vec<Parcel> = self
            .parcels
            .find(doc! { "status": { "$in": ["at_depot", "in_transit"] }, "van": { "$ne": null } })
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
                    waiting_since: p.waiting_since.unwrap_or(p.updated_at).timestamp_millis(),
                })
            })
            .collect();
        let plan = planner::plan(&self.config, input, &busy);

        let schedule = &self.config.schedule;
        let first_drop = schedule.first_drop_time();
        let minutes_of = |t: NaiveTime| f64::from(t.num_seconds_from_midnight()) / 60.0;
        let clock = |mins: f64| {
            let mins = mins.clamp(0.0, 24.0 * 60.0 - 1.0) as u32;
            NaiveTime::from_hms_opt(mins / 60, mins % 60, 0).unwrap_or_default()
        };
        let bson = |t: chrono::DateTime<Utc>| DateTime::from_millis(t.timestamp_millis());
        let now = DateTime::now();
        let mut routes = Vec::with_capacity(plan.routes.len());
        for planned in plan.routes {
            let first_leg = planned.stops.first().map_or(0.0, |s| s.drive_mins);
            let depart = at_local(date, first_drop) - Minutes::seconds((first_leg * 60.0) as i64);
            let mut elapsed = 0.0;
            let mut stops = Vec::with_capacity(planned.stops.len());
            for (s, seq) in planned.stops.into_iter().zip(1..) {
                elapsed += s.drive_mins;
                let eta = depart + Minutes::seconds((elapsed * 60.0) as i64);
                elapsed += s.service_mins;
                let (from, to) = planner::window(
                    minutes_of(first_drop),
                    minutes_of(local_time(eta)),
                    schedule.window_hours * 60.0,
                    schedule.window_step_hours * 60.0,
                );
                stops.push(Stop {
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
                    eta: Some(bson(eta)),
                    window_start: Some(bson(at_local(date, clock(from)))),
                    window_end: Some(bson(at_local(date, clock(to)))),
                    status: StopStatus::Pending,
                    completed_at: None,
                    installed: false,
                    recycled: false,
                    reason: None,
                });
            }
            let route = Route {
                route_id: route_id(),
                van: planned.van,
                area: planned.area,
                delivery_date: day.clone(),
                depart_at: Some(bson(depart)),
                status: RouteStatus::Planned,
                active: true,
                crew: None,
                stops,
                distance_km: planned.distance_km,
                return_km: planned.return_km,
                planned_mins: planned.planned_mins,
                volume_m3: planned.volume_m3,
                weight_kg: planned.weight_kg,
                planned_at: now,
                started_at: None,
                completed_at: None,
            };
            if let Err(e) = self.routes.insert_one(&route).session(uow.session()).await {
                return Err(if is_duplicate_key(&e) {
                    HubError::Conflict(format!("{} already has a route for {day}", route.van))
                } else {
                    e.into()
                });
            }
            let total = route.stops.len();
            let hhmm = |t: Option<DateTime>| {
                t.and_then(|t| chrono::DateTime::from_timestamp_millis(t.timestamp_millis()))
                    .map(|t| local_time(t).format("%H:%M").to_string())
                    .unwrap_or_default()
            };
            for stop in &route.stops {
                let claimed = self
                    .parcels
                    .update_many(
                        doc! {
                            "_id": { "$in": &stop.packages },
                            "status": { "$in": ["at_depot", "in_transit"] },
                        },
                        doc! {
                            "$set": {
                                "status": "planned",
                                "route_id": &route.route_id,
                                "stop": i64::from(stop.seq),
                                "delivery_date": &day,
                                "window_start": stop.window_start,
                                "window_end": stop.window_end,
                                "note": null,
                                "updated_at": now,
                            },
                            "$push": { "history": scan(
                                ParcelStatus::Planned,
                                format!(
                                    "Delivery booked for {} between {} and {} ({}, stop {} of {total})",
                                    day_label(date),
                                    hhmm(stop.window_start),
                                    hhmm(stop.window_end),
                                    route.van,
                                    stop.seq,
                                ),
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
                HoldReason::VanBusy => "held: the area's van has already left that day",
                HoldReason::VanFull => "held: the van was full, next day's run",
                HoldReason::TooBig => "held: too big or heavy for a van",
                HoldReason::UnknownArea => "held: postcode outside the delivery areas",
            };
            self.parcels
                .update_many(
                    doc! { "_id": { "$in": ids }, "status": { "$in": ["at_depot", "in_transit"] } },
                    doc! { "$set": { "note": note } },
                )
                .session(uow.session())
                .await?;
        }
        let stops: usize = routes.iter().map(|r| r.stops.len()).sum();
        self.plans
            .update_one(
                doc! { "_id": &day },
                doc! { "$set": {
                    "planned_at": now,
                    "routes": routes.len() as i64,
                    "stops": stops as i64,
                    "held": plan.held.len() as i64,
                } },
            )
            .upsert(true)
            .session(uow.session())
            .await?;
        Ok(PlanResult {
            delivery_date: day,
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
        let today = local_date(Utc::now()).to_string();
        if let Some(route) = self
            .routes
            .find_one(doc! { "_id": route_id, "status": "planned" })
            .session(uow.session())
            .await?
        {
            if !route.delivery_date.is_empty() && route.delivery_date != today {
                return Err(HubError::Conflict(if route.delivery_date > today {
                    format!("route {route_id} is for {}", route.delivery_date)
                } else {
                    format!(
                        "route {route_id} was for {} and didn't go out; its parcels go on the next plan",
                        route.delivery_date
                    )
                }));
            }
            let missing = self
                .parcels
                .count_documents(doc! {
                    "route_id": route_id,
                    "status": "planned",
                    "at_hub": { "$ne": true },
                })
                .session(uow.session())
                .await?;
            if missing > 0 {
                return Err(HubError::Conflict(format!(
                    "{missing} parcel(s) for route {route_id} haven't reached the hub yet"
                )));
            }
        }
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
        tracing::info!(
            route_id,
            van = route.van,
            crew,
            stops = route.stops.len(),
            "Route started"
        );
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
            return Err(HubError::Invalid(
                "no installation was ordered at this stop".into(),
            ));
        }
        if report.recycled && !wants(DeliveryService::Recycling) {
            return Err(HubError::Invalid(
                "no recycling was ordered at this stop".into(),
            ));
        }
        let delivered = report.outcome == Outcome::Delivered;
        let last = route.done() + 1 == route.stops.len();
        let index = (seq - 1) as usize;
        let now = DateTime::now();
        let field = |name: &str| format!("stops.{index}.{name}");
        let mut set = Document::new();
        set.insert(
            field("status"),
            if delivered { "delivered" } else { "failed" },
        );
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
                        "delivery_date": null,
                        "window_start": null,
                        "window_end": null,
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
            tracing::info!(
                route_id,
                van = route.van,
                stops = route.stops.len(),
                "Route complete"
            );
        }
        Ok(updated)
    }
}
