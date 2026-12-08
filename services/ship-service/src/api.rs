//! HTTP API: the doors and their trailers, departures, and sending a trailer early.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common_events::packing::Carrier;
use common_outbox::OutboxStats;
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, Document};
use mongodb::Collection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::dock::Dock;
use crate::model::{door, DepartureReason, LoadedPackage, Trailer, TrailerStatus};

pub fn routes(dock: Dock) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/doors", get(doors))
        .route("/api/trailers", get(trailers))
        .route("/api/trailers/{trailer_id}", get(one))
        .route("/api/trailers/{trailer_id}/depart", post(depart))
        .route("/api/shipping/summary", get(summary))
        .with_state(dock)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

async fn outbox_stats(State(dock): State<Dock>) -> ApiResult<OutboxStats> {
    Ok(Json(dock.outbox.stats().await?))
}

#[derive(Serialize)]
struct TrailerRow {
    trailer_id: String,
    carrier: Carrier,
    door: String,
    status: TrailerStatus,
    packages: u32,
    capacity: u32,
    weight_g: i64,
    opened_at: String,
    departs_at: Option<String>,
    departed_at: Option<String>,
    departure_reason: Option<DepartureReason>,
}

impl From<Trailer> for TrailerRow {
    fn from(t: Trailer) -> Self {
        Self {
            departs_at: (t.status == TrailerStatus::Loading).then(|| iso(t.departs_at)),
            trailer_id: t.trailer_id,
            carrier: t.carrier,
            door: t.door,
            status: t.status,
            packages: t.packages,
            capacity: t.capacity,
            weight_g: t.weight_g,
            opened_at: iso(t.opened_at),
            departed_at: t.departed_at.map(iso),
            departure_reason: t.departure_reason,
        }
    }
}

#[derive(Serialize)]
struct DoorRow {
    door: &'static str,
    carrier: Carrier,
    trailer: Option<TrailerRow>,
}

async fn doors(State(dock): State<Dock>) -> ApiResult<Vec<DoorRow>> {
    let mut rows = Vec::new();
    for carrier in Carrier::ALL {
        let trailer = dock
            .trailers
            .find_one(doc! { "carrier": to_bson(&carrier)?, "status": "loading" })
            .await?;
        rows.push(DoorRow {
            door: door(carrier),
            carrier,
            trailer: trailer.map(TrailerRow::from),
        });
    }
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct ListParams {
    status: Option<TrailerStatus>,
    limit: Option<i64>,
}

async fn trailers(
    State(dock): State<Dock>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<TrailerRow>> {
    let status = params.status.unwrap_or(TrailerStatus::Departed);
    let sort = match status {
        TrailerStatus::Loading => doc! { "opened_at": 1 },
        TrailerStatus::Departed => doc! { "departed_at": -1 },
    };
    let found: Vec<Trailer> = dock
        .trailers
        .find(doc! { "status": to_bson(&status)? })
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(found.into_iter().map(TrailerRow::from).collect()))
}

#[derive(Serialize)]
struct PackageRow {
    package_id: String,
    order_id: String,
    tracking_number: String,
    carton: String,
    weight_g: i64,
    loaded_at: String,
}

#[derive(Serialize)]
struct TrailerDetail {
    #[serde(flatten)]
    trailer: TrailerRow,
    package_list: Vec<PackageRow>,
}

async fn one(State(dock): State<Dock>, Path(trailer_id): Path<String>) -> Response {
    let found = async {
        let Some(trailer) = dock.trailers.find_one(doc! { "_id": &trailer_id }).await? else {
            return Ok::<_, mongodb::error::Error>(None);
        };
        let packages: Vec<LoadedPackage> = dock
            .packages
            .find(doc! { "trailer_id": &trailer_id })
            .sort(doc! { "loaded_at": -1 })
            .limit(500)
            .await?
            .try_collect()
            .await?;
        Ok(Some((trailer, packages)))
    }
    .await;
    match found {
        Ok(Some((trailer, packages))) => Json(TrailerDetail {
            trailer: TrailerRow::from(trailer),
            package_list: packages
                .into_iter()
                .map(|p| PackageRow {
                    package_id: p.package_id,
                    order_id: p.order_id,
                    tracking_number: p.tracking_number,
                    carton: p.carton,
                    weight_g: p.weight_g,
                    loaded_at: iso(p.loaded_at),
                })
                .collect(),
        })
        .into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no trailer {trailer_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// Send a loading trailer now, rather than waiting until it's full or due.
async fn depart(State(dock): State<Dock>, Path(trailer_id): Path<String>) -> Response {
    match dock
        .depart_now(&trailer_id, DepartureReason::Dispatched)
        .await
    {
        Ok(Some(_)) => match dock.trailers.find_one(doc! { "_id": &trailer_id }).await {
            Ok(Some(t)) => Json(TrailerRow::from(t)).into_response(),
            Ok(None) => error(StatusCode::NOT_FOUND, format!("no trailer {trailer_id}")),
            Err(e) => ApiError::from(e).into_response(),
        },
        Ok(None) => match dock.trailers.find_one(doc! { "_id": &trailer_id }).await {
            Ok(Some(_)) => error(StatusCode::CONFLICT, "already departed"),
            Ok(None) => error(StatusCode::NOT_FOUND, format!("no trailer {trailer_id}")),
            Err(e) => ApiError::from(e).into_response(),
        },
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Serialize)]
struct Summary {
    packages_loading: u64,
    trailers_loading: u64,
    orders_waiting_for_trailers: u64,
    orders_shipped_last_hour: u64,
    packages_shipped_last_hour: u64,
    departures_last_hour: u64,
    trailer_capacity: u32,
    departure_interval_secs: u64,
}

async fn summary(State(dock): State<Dock>) -> ApiResult<Summary> {
    let db = dock.outbox.database();
    let count = |name: &str| db.collection::<Document>(name);
    let packages: Collection<Document> = count("packages");
    let hour = seconds_ago(3600);
    Ok(Json(Summary {
        packages_loading: packages
            .count_documents(doc! { "status": "loaded" })
            .await?,
        trailers_loading: count("trailers")
            .count_documents(doc! { "status": "loading" })
            .await?,
        orders_waiting_for_trailers: count("shipments")
            .count_documents(doc! { "status": "loading" })
            .await?,
        orders_shipped_last_hour: count("shipments")
            .count_documents(doc! { "shipped_at": { "$gte": hour } })
            .await?,
        packages_shipped_last_hour: packages
            .count_documents(doc! { "departed_at": { "$gte": hour } })
            .await?,
        departures_last_hour: count("trailers")
            .count_documents(doc! { "departed_at": { "$gte": hour } })
            .await?,
        trailer_capacity: dock.settings.capacity,
        departure_interval_secs: dock.settings.departure_after.as_secs(),
    }))
}
