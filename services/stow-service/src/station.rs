//! HTTP API for stow stations: stowers claim totes and empty them into the bins stow
//! suggests; dashboards read the queue.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::options::ReturnDocument;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::handler::{StowError, StowHandler};
use crate::model::{Bin, ProductReplica, StowTote, ToteSource, ToteStatus};

const ATTEMPTS: u32 = 5;

pub fn routes(handler: StowHandler) -> Router {
    Router::new()
        .route("/api/stow-totes", get(list))
        .route("/api/stow-totes/claim", post(claim))
        .route("/api/stow-totes/in-flight", get(in_flight))
        .route("/api/stow-totes/{trip_id}", get(one))
        .route("/api/stow-totes/{trip_id}/stow", post(stow))
        .route("/api/stowing/summary", get(summary))
        .route("/api/opening-stock", post(opening_stock))
        .with_state(handler)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn stow_error(e: StowError) -> Response {
    match e {
        StowError::UnknownProduct(sku) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("no size or weight for SKU {sku} yet; try again shortly"),
        ),
        other => ApiError::from(other).into_response(),
    }
}

fn valid_stower(stower_id: &str) -> Result<String, Response> {
    let stower_id = stower_id.trim();
    if stower_id.is_empty() || stower_id.len() > 64 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "stower_id must be 1 to 64 characters",
        ));
    }
    Ok(stower_id.to_string())
}

/// Retry a transaction on transient errors (write conflicts between concurrent stowers).
async fn with_retries<T, F, Fut>(mut attempt_once: F) -> Result<T, StowError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, StowError>>,
{
    let mut attempt = 0;
    loop {
        attempt += 1;
        match attempt_once().await {
            Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                tokio::time::sleep(std::time::Duration::from_millis(20 * u64::from(attempt))).await
            }
            other => return other,
        }
    }
}

// ── Rows ────────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct ItemRow {
    sku: u64,
    name: String,
    receipt_id: String,
    received: u32,
    remaining: u32,
    stowed: u32,
    to_problem_solve: u32,
}

#[derive(Serialize)]
struct Location {
    floor: String,
    zone: String,
    aisle: String,
    bay: String,
    shelf: String,
    location_type: String,
}

#[derive(Serialize)]
struct SuggestionRow {
    sku: u64,
    name: String,
    bin_id: String,
    quantity: u32,
    location: Option<Location>,
}

#[derive(Serialize)]
struct ProblemRow {
    problem_id: String,
    sku: u64,
    name: String,
    quantity: u32,
    reason: common_events::problem_solve::ProblemReason,
    detail: String,
}

#[derive(Serialize)]
struct ToteRow {
    trip_id: String,
    tote_id: String,
    status: ToteStatus,
    source: ToteSource,
    stower_id: Option<String>,
    units: u32,
    remaining: u32,
    stowed: u32,
    to_problem_solve: u32,
    items: Vec<ItemRow>,
    suggestion: Option<SuggestionRow>,
    problems: Vec<ProblemRow>,
    created_at: String,
    claimed_at: Option<String>,
    completed_at: Option<String>,
}

async fn names(
    handler: &StowHandler,
    skus: Vec<u64>,
) -> mongodb::error::Result<HashMap<u64, String>> {
    let ids: Vec<i64> = skus.into_iter().map(|s| s as i64).collect();
    let found: Vec<ProductReplica> = handler
        .products()
        .find(doc! { "_id": { "$in": ids } })
        .await?
        .try_collect()
        .await?;
    Ok(found.into_iter().map(|p| (p.sku, p.name)).collect())
}

async fn rows(handler: &StowHandler, totes: Vec<StowTote>) -> Result<Vec<ToteRow>, ApiError> {
    let names = names(
        handler,
        totes
            .iter()
            .flat_map(|t| t.items.iter().map(|i| i.sku))
            .collect(),
    )
    .await?;
    let bin_ids: Vec<&str> = totes
        .iter()
        .filter_map(|t| t.suggestion.as_ref().map(|s| s.bin_id.as_str()))
        .collect();
    let bins: HashMap<String, Bin> = if bin_ids.is_empty() {
        HashMap::new()
    } else {
        handler
            .bins()
            .find(doc! { "_id": { "$in": bin_ids } })
            .await?
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .map(|b| (b.id.clone(), b))
            .collect()
    };
    let name = |sku: u64| names.get(&sku).cloned().unwrap_or_default();
    Ok(totes
        .into_iter()
        .map(|t| ToteRow {
            units: t.units(),
            remaining: t.remaining(),
            stowed: t.items.iter().map(|i| i.stowed).sum(),
            to_problem_solve: t.items.iter().map(|i| i.to_problem_solve).sum(),
            items: t
                .items
                .iter()
                .map(|i| ItemRow {
                    sku: i.sku,
                    name: name(i.sku),
                    receipt_id: i.receipt_id.clone(),
                    received: i.received,
                    remaining: i.remaining,
                    stowed: i.stowed,
                    to_problem_solve: i.to_problem_solve,
                })
                .collect(),
            suggestion: t.suggestion.as_ref().map(|s| SuggestionRow {
                sku: s.sku,
                name: name(s.sku),
                bin_id: s.bin_id.clone(),
                quantity: s.quantity,
                location: bins.get(&s.bin_id).map(|b| Location {
                    floor: b.spec.floor.clone(),
                    zone: b.spec.zone.clone(),
                    aisle: b.spec.aisle.clone(),
                    bay: b.spec.bay.clone(),
                    shelf: b.spec.shelf.clone(),
                    location_type: b.spec.location_type.clone(),
                }),
            }),
            problems: t
                .problems
                .iter()
                .map(|p| ProblemRow {
                    problem_id: p.problem_id.clone(),
                    sku: p.sku,
                    name: name(p.sku),
                    quantity: p.quantity,
                    reason: p.reason,
                    detail: p.detail.clone(),
                })
                .collect(),
            trip_id: t.trip_id,
            tote_id: t.tote_id,
            status: t.status,
            source: t.source,
            stower_id: t.stower_id,
            created_at: iso(t.created_at),
            claimed_at: t.claimed_at.map(iso),
            completed_at: t.completed_at.map(iso),
        })
        .collect())
}

async fn row(handler: &StowHandler, tote: StowTote) -> Result<ToteRow, ApiError> {
    Ok(rows(handler, vec![tote]).await?.remove(0))
}

fn respond(handler_result: Result<ToteRow, ApiError>, status: StatusCode) -> Response {
    match handler_result {
        Ok(row) => (status, Json(row)).into_response(),
        Err(e) => e.into_response(),
    }
}

// ── Reading ─────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ListParams {
    status: Option<ToteStatus>,
    limit: Option<i64>,
}

/// Waiting and stowing totes oldest first; done ones most recently finished first.
async fn list(
    State(handler): State<StowHandler>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<ToteRow>> {
    let status = params.status.unwrap_or(ToteStatus::Waiting);
    let sort = match status {
        ToteStatus::Done => doc! { "completed_at": -1 },
        _ => doc! { "created_at": 1 },
    };
    let totes: Vec<StowTote> = handler
        .totes()
        .find(doc! { "status": to_bson(&status)? })
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(rows(&handler, totes).await?))
}

async fn one(State(handler): State<StowHandler>, Path(trip_id): Path<String>) -> Response {
    match handler.totes().find_one(doc! { "_id": &trip_id }).await {
        Ok(Some(tote)) => respond(row(&handler, tote).await, StatusCode::OK),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no tote trip {trip_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

// ── Claiming and stowing ────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct StowerRequest {
    stower_id: String,
}

/// Give a stower the tote that's waited longest, or the one they already have, with a bin
/// for its first units.
///
/// - 201 new, 200 resumed, 204 nothing to stow, 503 a product's details haven't arrived yet.
#[derive(Deserialize)]
struct OpeningStockRequest {
    sku: u64,
    quantity: u32,
}

/// Opening stock for a new (or emptied) building, put straight into bins: up to 25 bins per
/// call, so call again with what's left until `placed` is 0 or everything is in.
async fn opening_stock(
    State(handler): State<StowHandler>,
    Json(request): Json<OpeningStockRequest>,
) -> Response {
    if request.quantity == 0 || request.quantity > 1_000_000 {
        return error(StatusCode::BAD_REQUEST, "quantity must be 1 to 1000000");
    }
    let result = with_retries(|| async {
        let mut uow = handler.outbox().begin().await?;
        let placed = handler
            .opening_stock(&mut uow, request.sku, request.quantity)
            .await?;
        uow.commit().await?;
        Ok::<_, StowError>(placed)
    })
    .await;
    match result {
        Ok(placed) => Json(placed).into_response(),
        Err(StowError::UnknownProduct(sku)) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("unknown sku {sku}"),
        ),
        Err(e) => ApiError::from(e.to_string()).into_response(),
    }
}

/// A tote claimed this long ago and still not finished is offered to the next stower: whoever
/// had it has gone (it's longer than any break).
const CLAIM_TIMEOUT_MS: i64 = 45 * 60 * 1000;

/// Give a stower the oldest waiting tote, or the one they already have. A tote someone claimed
/// over 45 minutes ago and hasn't finished is up for grabs again, suggestion and all.
async fn claim(State(handler): State<StowHandler>, Json(request): Json<StowerRequest>) -> Response {
    let stower_id = match valid_stower(&request.stower_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let claimed = async {
        if let Some(mine) = handler
            .totes()
            .find_one(doc! { "stower_id": &stower_id, "status": "stowing" })
            .await?
        {
            return Ok::<_, mongodb::error::Error>(Some((StatusCode::OK, mine)));
        }
        let stale = DateTime::from_millis(DateTime::now().timestamp_millis() - CLAIM_TIMEOUT_MS);
        let claimed = handler
            .totes()
            .find_one_and_update(
                doc! { "$or": [
                    { "status": "waiting" },
                    // Claimed, but left: the stower went home mid-tote, holding the bin
                    // space suggested for it. The next stower carries on from there.
                    { "status": "stowing", "claimed_at": { "$lt": stale } },
                ] },
                doc! { "$set": {
                    "status": "stowing",
                    "stower_id": &stower_id,
                    "claimed_at": DateTime::now(),
                } },
            )
            .sort(doc! { "created_at": 1 })
            .return_document(ReturnDocument::After)
            .await?;
        Ok(claimed.map(|t| (StatusCode::CREATED, t)))
    }
    .await;
    let (status, tote) = match claimed {
        Ok(Some(found)) => found,
        Ok(None) => return StatusCode::NO_CONTENT.into_response(),
        Err(e) => return ApiError::from(e).into_response(),
    };
    if tote.suggestion.is_some() {
        return respond(row(&handler, tote).await, status);
    }
    let trip_id = tote.trip_id.clone();
    let suggested = with_retries(|| async {
        let mut uow = handler.outbox().begin().await?;
        let tote = handler
            .totes()
            .find_one(doc! { "_id": &trip_id })
            .session(uow.session())
            .await?
            .ok_or_else(|| {
                mongodb::error::Error::custom(format!("tote trip {trip_id} vanished"))
            })?;
        if tote.suggestion.is_some() || tote.status != ToteStatus::Stowing {
            uow.abort().await;
            return Ok(tote);
        }
        let tote = handler.suggest_next(&mut uow, tote).await?;
        uow.commit().await?;
        Ok(tote)
    })
    .await;
    match suggested {
        Ok(tote) => respond(row(&handler, tote).await, status),
        Err(e) => stow_error(e),
    }
}

#[derive(Deserialize)]
struct StowRequest {
    stower_id: String,
    /// The bin the stower scanned.
    bin_id: String,
    /// The item the stower scanned.
    sku: u64,
}

enum Stowed {
    Done(Box<StowTote>),
    NotFound,
    NotYours,
    NothingToStow,
    WrongBin(String),
    WrongItem(u64),
}

/// Confirm the suggested put-away: the stower scanned the suggested bin and the item. Records
/// it, publishes `ItemStowed`, and returns the tote with its next suggestion (or finished).
///
/// - 200 with the tote; 404 unknown; 409 not this stower's tote, nothing left to stow, or the
///   wrong bin or item was scanned (the message says which was expected).
async fn stow(
    State(handler): State<StowHandler>,
    Path(trip_id): Path<String>,
    Json(request): Json<StowRequest>,
) -> Response {
    let stower_id = match valid_stower(&request.stower_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let bin_id = request.bin_id.trim().to_string();
    let outcome =
        with_retries(|| try_stow(&handler, &trip_id, &stower_id, &bin_id, request.sku)).await;
    match outcome {
        Ok(Stowed::Done(tote)) => respond(row(&handler, *tote).await, StatusCode::OK),
        Ok(Stowed::NotFound) => error(StatusCode::NOT_FOUND, format!("no tote trip {trip_id}")),
        Ok(Stowed::NotYours) => error(StatusCode::CONFLICT, "that tote isn't yours to stow"),
        Ok(Stowed::NothingToStow) => error(StatusCode::CONFLICT, "nothing left to stow"),
        Ok(Stowed::WrongBin(expected)) => error(
            StatusCode::CONFLICT,
            format!("wrong bin: stow into {expected}"),
        ),
        Ok(Stowed::WrongItem(expected)) => error(
            StatusCode::CONFLICT,
            format!("wrong item: the next item to stow is SKU {expected}"),
        ),
        Err(e) => stow_error(e),
    }
}

async fn try_stow(
    handler: &StowHandler,
    trip_id: &str,
    stower_id: &str,
    bin_id: &str,
    sku: u64,
) -> Result<Stowed, StowError> {
    let mut uow = handler.outbox().begin().await?;
    let Some(tote) = handler
        .totes()
        .find_one(doc! { "_id": trip_id })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Stowed::NotFound);
    };
    let refusal = match &tote.suggestion {
        _ if tote.status != ToteStatus::Stowing || tote.stower_id.as_deref() != Some(stower_id) => {
            Some(Stowed::NotYours)
        }
        None => Some(Stowed::NothingToStow),
        Some(s) if !s.bin_id.eq_ignore_ascii_case(bin_id) => {
            Some(Stowed::WrongBin(s.bin_id.clone()))
        }
        Some(s) if s.sku != sku => Some(Stowed::WrongItem(s.sku)),
        Some(_) => None,
    };
    if let Some(refusal) = refusal {
        uow.abort().await;
        return Ok(refusal);
    }
    let tote = handler.stow_suggested(&mut uow, tote).await?;
    uow.commit().await?;
    Ok(Stowed::Done(Box::new(tote)))
}

// ── Summary ─────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct Summary {
    totes_waiting: u64,
    units_waiting: i64,
    totes_stowing: u64,
    active_stowers: u64,
    units_stowed_last_minute: i64,
    units_stowed_last_hour: i64,
    totes_done_last_hour: u64,
    units_to_problem_solve_last_hour: i64,
    oldest_waiting_secs: Option<i64>,
}

/// Units of one SKU waiting in totes.
#[derive(Serialize)]
struct InFlight {
    sku: u64,
    units: i64,
}

/// `GET /api/stow-totes/in-flight`: units per SKU still to stow, in totes waiting for a stower
/// or being stowed (including units Problem Solve sent back).
async fn in_flight(State(handler): State<StowHandler>) -> ApiResult<Vec<InFlight>> {
    let rows: Vec<Document> = handler
        .outbox()
        .database()
        .collection::<Document>("stow_totes")
        .aggregate([
            doc! { "$match": { "status": { "$in": ["waiting", "stowing"] } } },
            doc! { "$unwind": "$items" },
            doc! { "$match": { "items.remaining": { "$gt": 0 } } },
            doc! { "$group": {
                "_id": "$items.sku",
                "units": { "$sum": { "$toLong": "$items.remaining" } },
            } },
        ])
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        rows.iter()
            .filter_map(|d| {
                Some(InFlight {
                    sku: d.get_i64("_id").ok()? as u64,
                    units: d.get_i64("units").ok()?,
                })
            })
            .collect(),
    ))
}

async fn summary(State(handler): State<StowHandler>) -> ApiResult<Summary> {
    let db = handler.outbox().database();
    let totes = db.collection::<Document>("stow_totes");
    let sum = |collection: &str, pipeline: Vec<Document>| {
        let c = db.collection::<Document>(collection);
        async move {
            let d = c.aggregate(pipeline).await?.try_next().await?;
            Ok::<_, mongodb::error::Error>(
                d.and_then(|d| d.get_i64("n").ok().or(d.get_i32("n").ok().map(i64::from)))
                    .unwrap_or(0),
            )
        }
    };
    let units_waiting = sum(
        "stow_totes",
        vec![
            doc! { "$match": { "status": "waiting" } },
            doc! { "$unwind": "$items" },
            doc! { "$group": { "_id": null, "n": { "$sum": { "$toLong": "$items.remaining" } } } },
        ],
    )
    .await?;
    let stowed_since = |secs: i64| {
        vec![
            doc! { "$match": { "stowed_at": { "$gte": seconds_ago(secs) } } },
            doc! { "$group": { "_id": null, "n": { "$sum": { "$toLong": "$quantity" } } } },
        ]
    };
    let units_to_problem_solve_last_hour = sum(
        "stow_totes",
        vec![
            doc! { "$match": { "completed_at": { "$gte": seconds_ago(3600) } } },
            doc! { "$unwind": "$problems" },
            doc! { "$group": { "_id": null, "n": { "$sum": { "$toLong": "$problems.quantity" } } } },
        ],
    )
    .await?;
    let oldest = handler
        .totes()
        .find_one(doc! { "status": "waiting" })
        .sort(doc! { "created_at": 1 })
        .await?;
    Ok(Json(Summary {
        totes_waiting: totes.count_documents(doc! { "status": "waiting" }).await?,
        units_waiting,
        totes_stowing: totes.count_documents(doc! { "status": "stowing" }).await?,
        active_stowers: totes
            .distinct("stower_id", doc! { "status": "stowing" })
            .await?
            .len() as u64,
        units_stowed_last_minute: sum("stowed_items", stowed_since(60)).await?,
        units_stowed_last_hour: sum("stowed_items", stowed_since(3600)).await?,
        totes_done_last_hour: totes
            .count_documents(doc! { "completed_at": { "$gte": seconds_ago(3600) } })
            .await?,
        units_to_problem_solve_last_hour,
        oldest_waiting_secs: oldest
            .map(|t| (DateTime::now().timestamp_millis() - t.created_at.timestamp_millis()) / 1000),
    }))
}
