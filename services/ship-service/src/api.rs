//! HTTP API: the doors and their trailers, departures, and sending a trailer early.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use std::collections::HashMap;

use common_events::orders::DeliveryService;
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
    /// Packages whose delivery includes installation, and taking an old appliance away.
    installations: u32,
    recycling: u32,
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
            installations: 0,
            recycling: 0,
        }
    }
}

/// Trailers as rows, with how many of their deliveries include each service.
async fn trailer_rows(
    dock: &Dock,
    trailers: Vec<Trailer>,
) -> Result<Vec<TrailerRow>, mongodb::error::Error> {
    let ids: Vec<&str> = trailers.iter().map(|t| t.trailer_id.as_str()).collect();
    let mut counts: HashMap<(String, String), u32> = HashMap::new();
    let mut cursor = dock
        .packages
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": { "trailer_id": { "$in": ids }, "services.0": { "$exists": true } } },
            doc! { "$unwind": "$services" },
            doc! { "$group": { "_id": { "trailer": "$trailer_id", "service": "$services" }, "n": { "$sum": 1 } } },
        ])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        let id = d.get_document("_id").ok();
        let key =
            id.and_then(|id| Some((id.get_str("trailer").ok()?, id.get_str("service").ok()?)));
        if let Some((trailer, service)) = key {
            counts.insert(
                (trailer.to_string(), service.to_string()),
                d.get_i32("n").unwrap_or(0) as u32,
            );
        }
    }
    Ok(trailers
        .into_iter()
        .map(|t| {
            let count = |service: &str| {
                counts
                    .get(&(t.trailer_id.clone(), service.to_string()))
                    .copied()
                    .unwrap_or(0)
            };
            let (installations, recycling) = (count("installation"), count("recycling"));
            TrailerRow {
                installations,
                recycling,
                ..TrailerRow::from(t)
            }
        })
        .collect())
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
        let trailer = match trailer {
            Some(t) => trailer_rows(&dock, vec![t]).await?.pop(),
            None => None,
        };
        rows.push(DoorRow {
            door: door(carrier),
            carrier,
            trailer,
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
    Ok(Json(trailer_rows(&dock, found).await?))
}

#[derive(Serialize)]
struct PackageRow {
    package_id: String,
    order_id: String,
    tracking_number: String,
    carton: String,
    weight_g: i64,
    loaded_at: String,
    services: Vec<DeliveryService>,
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
        let trailer = trailer_rows(&dock, vec![trailer]).await?.remove(0);
        Ok(Some((trailer, packages)))
    }
    .await;
    match found {
        Ok(Some((trailer, packages))) => Json(TrailerDetail {
            trailer,
            package_list: packages
                .into_iter()
                .map(|p| PackageRow {
                    package_id: p.package_id,
                    order_id: p.order_id,
                    tracking_number: p.tracking_number,
                    carton: p.carton,
                    weight_g: p.weight_g,
                    loaded_at: iso(p.loaded_at),
                    services: p.services,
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
            Ok(Some(t)) => match trailer_rows(&dock, vec![t]).await {
                Ok(mut rows) => Json(rows.remove(0)).into_response(),
                Err(e) => ApiError::from(e).into_response(),
            },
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
    two_person_capacity: u32,
    departure_interval_secs: u64,
    /// Local times the trunk to the partner's hub leaves, "HH:MM".
    two_person_departs: Vec<String>,
    /// Large items that left in the last hour with installation, or old-appliance collection,
    /// booked.
    installations_shipped_last_hour: u64,
    recycling_shipped_last_hour: u64,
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
        two_person_capacity: dock.settings.two_person_capacity,
        installations_shipped_last_hour: packages
            .count_documents(doc! { "departed_at": { "$gte": hour }, "services": "installation" })
            .await?,
        recycling_shipped_last_hour: packages
            .count_documents(doc! { "departed_at": { "$gte": hour }, "services": "recycling" })
            .await?,
        departure_interval_secs: dock.settings.departure_after.as_secs(),
        two_person_departs: dock
            .settings
            .two_person_departs
            .iter()
            .map(|t| t.format("%H:%M").to_string())
            .collect(),
    }))
}
