//! HTTP API: the hub (linehaul, parcels, vans), route planning, crews' stop updates, and
//! customer tracking.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common_events::orders::{Address, DeliveryService};
use common_outbox::OutboxStats;
use common_runtime::api::{iso, regex_escape, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, Document};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::hub::{Hub, HubError, Outcome, StopReport};
use crate::model::{
    Linehaul, LinehaulStatus, Parcel, ParcelStatus, Route, RouteStatus, Scan, StopStatus,
};
use crate::planner::HoldReason;

pub fn routes(hub: Hub) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/depot/summary", get(summary))
        .route("/api/linehaul", get(linehaul))
        .route("/api/linehaul/{trailer_id}/arrive", post(arrive))
        .route("/api/parcels", get(parcels))
        .route("/api/vans", get(vans))
        .route("/api/routes", get(list_routes))
        .route("/api/routes/plan", post(plan))
        .route("/api/routes/{route_id}", get(one_route))
        .route("/api/routes/{route_id}/start", post(start))
        .route("/api/routes/{route_id}/stops/{seq}/complete", post(complete))
        .route("/api/tracking/{query}", get(tracking))
        .with_state(hub)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

impl IntoResponse for HubError {
    fn into_response(self) -> Response {
        match self {
            HubError::NotFound(m) => error(StatusCode::NOT_FOUND, m),
            HubError::Conflict(m) => error(StatusCode::CONFLICT, m),
            HubError::Invalid(m) => error(StatusCode::UNPROCESSABLE_ENTITY, m),
            HubError::Store(e) => ApiError::from(e).into_response(),
        }
    }
}

async fn outbox_stats(State(hub): State<Hub>) -> ApiResult<OutboxStats> {
    Ok(Json(hub.outbox.stats().await?))
}

#[derive(Serialize)]
struct LinehaulRow {
    trailer_id: String,
    door: String,
    packages: u32,
    status: LinehaulStatus,
    departed_at: String,
    arrived_at: Option<String>,
    exceptions: u32,
}

impl From<Linehaul> for LinehaulRow {
    fn from(l: Linehaul) -> Self {
        Self {
            trailer_id: l.trailer_id,
            door: l.door,
            packages: l.packages,
            status: l.status,
            departed_at: iso(l.departed_at),
            arrived_at: l.arrived_at.map(iso),
            exceptions: l.exceptions,
        }
    }
}

#[derive(Serialize)]
struct ScanRow {
    at: String,
    status: ParcelStatus,
    note: String,
}

impl From<Scan> for ScanRow {
    fn from(s: Scan) -> Self {
        Self {
            at: iso(s.at),
            status: s.status,
            note: s.note,
        }
    }
}

#[derive(Serialize)]
struct ParcelRow {
    package_id: String,
    order_id: String,
    tracking_number: String,
    trailer_id: String,
    carton: String,
    length_mm: u32,
    width_mm: u32,
    height_mm: u32,
    weight_g: u32,
    services: Vec<DeliveryService>,
    address: Option<Address>,
    van: Option<String>,
    area: Option<String>,
    status: ParcelStatus,
    attempts: u32,
    route_id: Option<String>,
    stop: Option<u32>,
    waiting_since: Option<String>,
    delivered_at: Option<String>,
    installed: bool,
    recycled: bool,
    note: Option<String>,
    updated_at: String,
}

impl From<Parcel> for ParcelRow {
    fn from(p: Parcel) -> Self {
        Self {
            package_id: p.package_id,
            order_id: p.order_id,
            tracking_number: p.tracking_number,
            trailer_id: p.trailer_id,
            carton: p.carton,
            length_mm: p.length_mm,
            width_mm: p.width_mm,
            height_mm: p.height_mm,
            weight_g: p.weight_g,
            services: p.services,
            address: p.address,
            van: p.van,
            area: p.area,
            status: p.status,
            attempts: p.attempts,
            route_id: p.route_id,
            stop: p.stop,
            waiting_since: p.waiting_since.map(iso),
            delivered_at: p.delivered_at.map(iso),
            installed: p.installed,
            recycled: p.recycled,
            note: p.note,
            updated_at: iso(p.updated_at),
        }
    }
}

#[derive(Serialize)]
struct StopRow {
    seq: u32,
    address: Address,
    area: Option<String>,
    lat: f64,
    lon: f64,
    orders: Vec<String>,
    packages: Vec<String>,
    tracking_numbers: Vec<String>,
    services: Vec<DeliveryService>,
    leg_km: f64,
    drive_mins: f64,
    service_mins: f64,
    status: StopStatus,
    completed_at: Option<String>,
    installed: bool,
    recycled: bool,
    reason: Option<String>,
}

#[derive(Serialize)]
struct RouteRow {
    route_id: String,
    van: String,
    area: String,
    status: RouteStatus,
    crew: Option<String>,
    stops_total: usize,
    stops_done: usize,
    delivered: usize,
    failed: usize,
    /// The stop the crew is heading to.
    next_stop: Option<u32>,
    installations: usize,
    recycling: usize,
    distance_km: f64,
    return_km: f64,
    planned_mins: f64,
    volume_m3: f64,
    weight_kg: f64,
    planned_at: String,
    started_at: Option<String>,
    completed_at: Option<String>,
    stops: Vec<StopRow>,
}

impl From<Route> for RouteRow {
    fn from(r: Route) -> Self {
        let count = |status| r.stops.iter().filter(|s| s.status == status).count();
        let wanting = |service| {
            r.stops
                .iter()
                .filter(|s| s.services.contains(&service))
                .count()
        };
        Self {
            stops_total: r.stops.len(),
            stops_done: r.done(),
            delivered: count(StopStatus::Delivered),
            failed: count(StopStatus::Failed),
            next_stop: r.next_stop().map(|s| s.seq),
            installations: wanting(DeliveryService::Installation),
            recycling: wanting(DeliveryService::Recycling),
            route_id: r.route_id,
            van: r.van,
            area: r.area,
            status: r.status,
            crew: r.crew,
            distance_km: r.distance_km,
            return_km: r.return_km,
            planned_mins: r.planned_mins,
            volume_m3: r.volume_m3,
            weight_kg: r.weight_kg,
            planned_at: iso(r.planned_at),
            started_at: r.started_at.map(iso),
            completed_at: r.completed_at.map(iso),
            stops: r
                .stops
                .into_iter()
                .map(|s| StopRow {
                    seq: s.seq,
                    address: s.address,
                    area: s.area,
                    lat: s.lat,
                    lon: s.lon,
                    orders: s.orders,
                    packages: s.packages,
                    tracking_numbers: s.tracking_numbers,
                    services: s.services,
                    leg_km: s.leg_km,
                    drive_mins: s.drive_mins,
                    service_mins: s.service_mins,
                    status: s.status,
                    completed_at: s.completed_at.map(iso),
                    installed: s.installed,
                    recycled: s.recycled,
                    reason: s.reason,
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct Summary {
    depot: String,
    parcels: HashMap<&'static str, u64>,
    /// At the hub with a note saying why they didn't make a route.
    held: u64,
    linehaul_in_transit: u64,
    routes_planned: u64,
    routes_out: u64,
    routes_completed_last_24h: u64,
    delivered_last_24h: i64,
    failed_last_24h: i64,
    installed_last_24h: i64,
    recycled_last_24h: i64,
}

async fn summary(State(hub): State<Hub>) -> ApiResult<Summary> {
    let mut parcels = HashMap::new();
    for status in ParcelStatus::ALL {
        parcels.insert(
            status.as_str(),
            hub.parcels
                .count_documents(doc! { "status": status.as_str() })
                .await?,
        );
    }
    let since = seconds_ago(24 * 3600);
    let stops: Option<Document> = hub
        .routes
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": { "started_at": { "$gte": seconds_ago(3 * 24 * 3600) } } },
            doc! { "$unwind": "$stops" },
            doc! { "$match": { "stops.completed_at": { "$gte": since } } },
            doc! { "$group": {
                "_id": null,
                "delivered": { "$sum": { "$cond": [{ "$eq": ["$stops.status", "delivered"] }, 1, 0] } },
                "failed": { "$sum": { "$cond": [{ "$eq": ["$stops.status", "failed"] }, 1, 0] } },
                "installed": { "$sum": { "$cond": ["$stops.installed", 1, 0] } },
                "recycled": { "$sum": { "$cond": ["$stops.recycled", 1, 0] } },
            } },
        ])
        .await?
        .try_next()
        .await?;
    let stat = |name: &str| {
        stops
            .as_ref()
            .and_then(|d| d.get(name))
            .and_then(|v| v.as_i32().map(i64::from).or_else(|| v.as_i64()))
            .unwrap_or(0)
    };
    Ok(Json(Summary {
        depot: hub.config.depot.name.clone(),
        held: hub
            .parcels
            .count_documents(doc! { "status": "at_depot", "note": { "$ne": null } })
            .await?,
        parcels,
        linehaul_in_transit: hub
            .linehaul
            .count_documents(doc! { "status": "in_transit" })
            .await?,
        routes_planned: hub
            .routes
            .count_documents(doc! { "status": "planned" })
            .await?,
        routes_out: hub.routes.count_documents(doc! { "status": "out" }).await?,
        routes_completed_last_24h: hub
            .routes
            .count_documents(doc! { "completed_at": { "$gte": since } })
            .await?,
        delivered_last_24h: stat("delivered"),
        failed_last_24h: stat("failed"),
        installed_last_24h: stat("installed"),
        recycled_last_24h: stat("recycled"),
    }))
}

#[derive(Deserialize)]
struct LinehaulParams {
    status: Option<String>,
    limit: Option<i64>,
}

async fn linehaul(
    State(hub): State<Hub>,
    Query(params): Query<LinehaulParams>,
) -> ApiResult<Vec<LinehaulRow>> {
    let mut filter = Document::new();
    if let Some(status) = params.status.filter(|s| !s.is_empty()) {
        filter.insert("status", status);
    }
    let rows: Vec<Linehaul> = hub
        .linehaul
        .find(filter)
        .sort(doc! { "departed_at": -1 })
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(rows.into_iter().map(LinehaulRow::from).collect()))
}

async fn arrive(State(hub): State<Hub>, Path(trailer_id): Path<String>) -> Response {
    match hub.arrive(&trailer_id).await {
        Ok(l) => Json(LinehaulRow::from(l)).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct ParcelParams {
    status: Option<String>,
    van: Option<String>,
    /// Only parcels left off a route, with the reason.
    held: Option<bool>,
    q: Option<String>,
    limit: Option<i64>,
}

async fn parcels(
    State(hub): State<Hub>,
    Query(params): Query<ParcelParams>,
) -> ApiResult<Vec<ParcelRow>> {
    let mut filter = Document::new();
    if let Some(status) = params.status.filter(|s| !s.is_empty()) {
        filter.insert("status", status);
    }
    if let Some(van) = params.van.filter(|s| !s.is_empty()) {
        filter.insert("van", van);
    }
    if params.held == Some(true) {
        filter.insert("status", "at_depot");
        filter.insert("note", doc! { "$ne": null });
    }
    if let Some(q) = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        let pattern = format!("^{}", regex_escape(q));
        filter.insert(
            "$or",
            vec![
                doc! { "tracking_number": { "$regex": &pattern, "$options": "i" } },
                doc! { "order_id": { "$regex": &pattern, "$options": "i" } },
                doc! { "address.postcode": { "$regex": &pattern, "$options": "i" } },
            ],
        );
    }
    let rows: Vec<Parcel> = hub
        .parcels
        .find(filter)
        .sort(doc! { "updated_at": -1 })
        .limit(params.limit.unwrap_or(100).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(rows.into_iter().map(ParcelRow::from).collect()))
}

#[derive(Serialize)]
struct DistrictRow {
    code: String,
    town: String,
}

#[derive(Serialize)]
struct VanRow {
    van: String,
    area: String,
    districts: Vec<DistrictRow>,
    /// Parcels at the hub for this area, waiting for a route.
    waiting: u64,
    /// The van's active route, or its last one.
    route: Option<RouteRow>,
}

#[derive(Serialize)]
struct Vans {
    usable_m3: f64,
    max_weight_kg: f64,
    max_stops: usize,
    vans: Vec<VanRow>,
}

async fn vans(State(hub): State<Hub>) -> ApiResult<Vans> {
    let waiting: HashMap<String, u64> = hub
        .parcels
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": { "status": "at_depot" } },
            doc! { "$group": { "_id": "$van", "n": { "$sum": 1 } } },
        ])
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .filter_map(|d| {
            let van = d.get_str("_id").ok()?.to_string();
            let n = d.get_i32("n").ok()?;
            Some((van, n as u64))
        })
        .collect();
    let mut rows = Vec::with_capacity(hub.config.areas.len());
    let adhoc: Vec<crate::config::Area> = hub
        .config
        .adhoc_vans()
        .into_iter()
        .map(|van| crate::config::Area {
            van,
            name: "Ad hoc".into(),
            districts: Vec::new(),
        })
        .collect();
    for area in hub.config.areas.iter().chain(&adhoc) {
        let route = hub
            .routes
            .find_one(doc! { "van": &area.van })
            .sort(doc! { "active": -1, "planned_at": -1 })
            .await?;
        rows.push(VanRow {
            van: area.van.clone(),
            area: area.name.clone(),
            districts: area
                .districts
                .iter()
                .map(|d| DistrictRow {
                    code: d.code.clone(),
                    town: d.town.clone(),
                })
                .collect(),
            waiting: waiting.get(&area.van).copied().unwrap_or(0),
            route: route.map(RouteRow::from),
        });
    }
    let v = &hub.config.vans;
    Ok(Json(Vans {
        usable_m3: v.usable_m3(),
        max_weight_kg: v.max_weight_kg,
        max_stops: v.max_stops,
        vans: rows,
    }))
}

#[derive(Deserialize)]
struct RouteParams {
    status: Option<String>,
    van: Option<String>,
    limit: Option<i64>,
}

async fn list_routes(
    State(hub): State<Hub>,
    Query(params): Query<RouteParams>,
) -> ApiResult<Vec<RouteRow>> {
    let mut filter = Document::new();
    if let Some(status) = params.status.filter(|s| !s.is_empty()) {
        filter.insert("status", status);
    }
    if let Some(van) = params.van.filter(|s| !s.is_empty()) {
        filter.insert("van", van);
    }
    let rows: Vec<Route> = hub
        .routes
        .find(filter)
        .sort(doc! { "planned_at": -1 })
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(rows.into_iter().map(RouteRow::from).collect()))
}

async fn one_route(State(hub): State<Hub>, Path(route_id): Path<String>) -> Response {
    match hub.routes.find_one(doc! { "_id": &route_id }).await {
        Ok(Some(route)) => Json(RouteRow::from(route)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no route {route_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Serialize)]
struct HeldRow {
    package_id: String,
    reason: HoldReason,
}

/// Plan routes for every free van. 200 with the new routes (possibly none) and the parcels
/// left at the hub.
async fn plan(State(hub): State<Hub>) -> Response {
    match hub.plan().await {
        Ok(result) => Json(json!({
            "routes": result.routes.into_iter().map(RouteRow::from).collect::<Vec<_>>(),
            "held": result.held.into_iter().map(|(package_id, reason)| HeldRow { package_id, reason }).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct StartRequest {
    crew: String,
}

async fn start(
    State(hub): State<Hub>,
    Path(route_id): Path<String>,
    Json(request): Json<StartRequest>,
) -> Response {
    match hub.start(&route_id, &request.crew).await {
        Ok(route) => Json(RouteRow::from(route)).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
struct CompleteRequest {
    outcome: Outcome,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    recycled: bool,
    reason: Option<String>,
}

async fn complete(
    State(hub): State<Hub>,
    Path((route_id, seq)): Path<(String, u32)>,
    Json(request): Json<CompleteRequest>,
) -> Response {
    let report = StopReport {
        outcome: request.outcome,
        installed: request.installed,
        recycled: request.recycled,
        reason: request.reason,
    };
    match hub.complete_stop(&route_id, seq, report).await {
        Ok(route) => Json(RouteRow::from(route)).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Serialize)]
struct Tracked {
    package_id: String,
    tracking_number: String,
    order_id: String,
    status: ParcelStatus,
    services: Vec<DeliveryService>,
    /// Town and postcode only: tracking pages don't show the full address.
    town: Option<String>,
    postcode: Option<String>,
    van: Option<String>,
    area: Option<String>,
    attempts: u32,
    route_id: Option<String>,
    route_status: Option<RouteStatus>,
    /// "You're stop 23 of 31; the crew is on stop 19, so 4 stops away."
    stop: Option<u32>,
    stops_total: Option<usize>,
    now_serving: Option<u32>,
    stops_ahead: Option<usize>,
    /// At the plan's pace, from where the crew is now.
    minutes_away: Option<f64>,
    delivered_at: Option<String>,
    installed: bool,
    recycled: bool,
    note: Option<String>,
    history: Vec<ScanRow>,
}

/// Where's my delivery? By tracking number, order id or package id.
async fn tracking(State(hub): State<Hub>, Path(query): Path<String>) -> Response {
    let q = query.trim();
    let found: Result<Vec<Parcel>, _> = async {
        hub.parcels
            .find(doc! { "$or": [
                { "tracking_number": q },
                { "order_id": q },
                { "_id": q },
            ] })
            .limit(20)
            .await?
            .try_collect()
            .await
    }
    .await;
    let parcels = match found {
        Ok(p) if p.is_empty() => {
            return error(StatusCode::NOT_FOUND, format!("nothing found for {q}"))
        }
        Ok(p) => p,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let mut rows = Vec::with_capacity(parcels.len());
    for p in parcels {
        let route = match &p.route_id {
            Some(id) => match hub.routes.find_one(doc! { "_id": id }).await {
                Ok(r) => r,
                Err(e) => return ApiError::from(e).into_response(),
            },
            None => None,
        };
        let live = route.as_ref().filter(|r| r.status != RouteStatus::Complete);
        let ahead = |r: &Route, seq: u32| {
            r.stops
                .iter()
                .filter(|s| s.seq < seq && s.status == StopStatus::Pending)
                .count()
        };
        let pending = p.status == ParcelStatus::Planned || p.status == ParcelStatus::OutForDelivery;
        rows.push(Tracked {
            route_status: route.as_ref().map(|r| r.status),
            stops_total: route.as_ref().map(|r| r.stops.len()),
            now_serving: live
                .filter(|r| r.status == RouteStatus::Out)
                .and_then(|r| r.next_stop().map(|s| s.seq)),
            stops_ahead: live
                .zip(p.stop)
                .filter(|_| pending)
                .map(|(r, seq)| ahead(r, seq)),
            minutes_away: live
                .filter(|r| r.status == RouteStatus::Out)
                .zip(p.stop)
                .filter(|_| pending)
                .and_then(|(r, seq)| r.minutes_until(seq))
                .map(|m| m.round()),
            stop: p.stop,
            package_id: p.package_id,
            tracking_number: p.tracking_number,
            order_id: p.order_id,
            status: p.status,
            services: p.services,
            town: p.address.as_ref().map(|a| a.town.clone()),
            postcode: p.address.as_ref().map(|a| a.postcode.clone()),
            van: route.as_ref().map(|r| r.van.clone()).or(p.van),
            area: p.area,
            attempts: p.attempts,
            route_id: p.route_id,
            delivered_at: p.delivered_at.map(iso),
            installed: p.installed,
            recycled: p.recycled,
            note: p.note,
            history: p.history.into_iter().map(ScanRow::from).collect(),
        });
    }
    Json(json!({ "query": q, "parcels": rows })).into_response()
}
