//! HTTP API: counters claim and submit counts; dashboards read the queue and the results.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use common_events::icqa::{BinCounted, CountReason};
use common_events::EventEnvelope;
use common_events::Sku;
use common_outbox::{Outbox, OutboxError, OutboxStats};
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::options::ReturnDocument;
use mongodb::Collection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::model::{CountStatus, CountTask};

/// Attempts for a transaction that hits a write conflict.
const ATTEMPTS: u32 = 5;
const MAX_COUNT: u32 = 100_000;

pub fn routes(outbox: Outbox) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/counts", get(list))
        .route("/api/counts/claim", post(claim))
        .route("/api/counts/{count_id}", get(one))
        .route("/api/counts/{count_id}/submit", post(submit))
        .route("/api/icqa/summary", get(summary))
        .with_state(outbox)
}

fn counts(outbox: &Outbox) -> Collection<CountTask> {
    outbox.database().collection("counts")
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

async fn outbox_stats(State(outbox): State<Outbox>) -> ApiResult<OutboxStats> {
    Ok(Json(outbox.stats().await?))
}

#[derive(Serialize)]
struct CountRow {
    count_id: String,
    sku: Sku,
    bin_id: String,
    reason: CountReason,
    status: CountStatus,
    shorts: u32,
    units_short: u32,
    created_at: String,
    counter_id: Option<String>,
    assigned_at: Option<String>,
    counted: Option<u32>,
    counted_at: Option<String>,
    books_before: Option<i64>,
    variance: Option<i64>,
    adjusted_at: Option<String>,
}

impl From<CountTask> for CountRow {
    fn from(c: CountTask) -> Self {
        Self {
            count_id: c.count_id,
            sku: c.sku,
            bin_id: c.bin_id,
            reason: c.reason,
            status: c.status,
            shorts: c.shorts,
            units_short: c.units_short,
            created_at: iso(c.created_at),
            counter_id: c.counter_id,
            assigned_at: c.assigned_at.map(iso),
            counted: c.counted,
            counted_at: c.counted_at.map(iso),
            books_before: c.books_before,
            variance: c.variance,
            adjusted_at: c.adjusted_at.map(iso),
        }
    }
}

#[derive(Deserialize)]
struct ListParams {
    status: Option<CountStatus>,
    limit: Option<i64>,
}

/// Unfinished counts oldest first (all of them, or open / assigned only); completed ones most
/// recently counted first.
async fn list(
    State(outbox): State<Outbox>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<CountRow>> {
    let (filter, sort) = match params.status {
        Some(CountStatus::Completed) => (doc! { "status": "completed" }, doc! { "counted_at": -1 }),
        Some(status) => (
            doc! { "status": to_bson(&status)? },
            doc! { "created_at": 1 },
        ),
        None => (doc! { "open": true }, doc! { "created_at": 1 }),
    };
    let found: Vec<CountTask> = counts(&outbox)
        .find(filter)
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(found.into_iter().map(CountRow::from).collect()))
}

async fn one(State(outbox): State<Outbox>, Path(count_id): Path<String>) -> Response {
    match counts(&outbox).find_one(doc! { "_id": &count_id }).await {
        Ok(Some(count)) => Json(CountRow::from(count)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no count {count_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

fn valid_counter(counter_id: &str) -> Result<String, Response> {
    let counter_id = counter_id.trim();
    if counter_id.is_empty() || counter_id.len() > 64 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "counter_id must be 1 to 64 characters",
        ));
    }
    Ok(counter_id.to_string())
}

#[derive(Deserialize)]
struct ClaimRequest {
    counter_id: String,
}

/// A count claimed this long ago and still not submitted is offered to the next counter:
/// whoever had it has gone (it's longer than any break).
const CLAIM_TIMEOUT_MS: i64 = 45 * 60 * 1000;

/// Give a counter the oldest open count, or the one they already have. A count someone
/// claimed over 45 minutes ago and hasn't submitted is up for grabs again.
///
/// - 201 new, 200 resumed, 204 nothing to count.
async fn claim(State(outbox): State<Outbox>, Json(request): Json<ClaimRequest>) -> Response {
    let counter_id = match valid_counter(&request.counter_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = async {
        if let Some(mine) = counts(&outbox)
            .find_one(doc! { "counter_id": &counter_id, "status": "assigned" })
            .await?
        {
            return Ok::<_, mongodb::error::Error>(Some((StatusCode::OK, mine)));
        }
        // One document, updated atomically: two counters can't claim the same count.
        let stale = DateTime::from_millis(DateTime::now().timestamp_millis() - CLAIM_TIMEOUT_MS);
        let claimed = counts(&outbox)
            .find_one_and_update(
                doc! { "$or": [
                    { "status": "open" },
                    // Claimed, but left: the counter went home mid-count.
                    { "status": "assigned", "assigned_at": { "$lt": stale } },
                ] },
                doc! { "$set": {
                    "status": "assigned",
                    "counter_id": &counter_id,
                    "assigned_at": DateTime::now(),
                } },
            )
            .sort(doc! { "created_at": 1 })
            .return_document(ReturnDocument::After)
            .await?;
        Ok(claimed.map(|c| (StatusCode::CREATED, c)))
    }
    .await;
    match result {
        Ok(Some((status, count))) => {
            if status == StatusCode::CREATED {
                tracing::info!(count_id = count.count_id, counter_id, "Count claimed");
            }
            (status, Json(CountRow::from(count))).into_response()
        }
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
struct SubmitRequest {
    counter_id: String,
    counted: u32,
}

enum Submitted {
    Done(Box<CountTask>),
    NotFound,
    AlreadyCounted,
    /// Not claimed by this counter (unclaimed, or someone else's).
    NotYours(Option<String>),
}

/// Record a count and publish `BinCounted`, in one transaction. Inventory corrects its books
/// to it; the variance appears on the count a moment later.
///
/// - 200 with the count; 400 bad input; 404 unknown; 409 already counted.
async fn submit(
    State(outbox): State<Outbox>,
    Path(count_id): Path<String>,
    Json(request): Json<SubmitRequest>,
) -> Response {
    let counter_id = match valid_counter(&request.counter_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    if request.counted > MAX_COUNT {
        return error(
            StatusCode::BAD_REQUEST,
            format!("counted must be 0 to {MAX_COUNT}"),
        );
    }
    let mut attempt = 0;
    let outcome = loop {
        attempt += 1;
        match try_submit(&outbox, &count_id, &counter_id, request.counted).await {
            Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                tokio::time::sleep(std::time::Duration::from_millis(20 * u64::from(attempt))).await
            }
            other => break other,
        }
    };
    match outcome {
        Ok(Submitted::Done(count)) => Json(CountRow::from(*count)).into_response(),
        Ok(Submitted::NotFound) => error(StatusCode::NOT_FOUND, format!("no count {count_id}")),
        Ok(Submitted::AlreadyCounted) => error(StatusCode::CONFLICT, "already counted"),
        Ok(Submitted::NotYours(None)) => error(
            StatusCode::CONFLICT,
            "claim this count before submitting it",
        ),
        Ok(Submitted::NotYours(Some(other))) => error(
            StatusCode::CONFLICT,
            format!("{other} has this count now; claim another"),
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

async fn try_submit(
    outbox: &Outbox,
    count_id: &str,
    counter_id: &str,
    counted: u32,
) -> Result<Submitted, OutboxError> {
    let mut uow = outbox.begin().await?;
    let Some(count) = counts(outbox)
        .find_one(doc! { "_id": count_id })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Submitted::NotFound);
    };
    if count.status == CountStatus::Completed {
        uow.abort().await;
        return Ok(Submitted::AlreadyCounted);
    }
    if count.status != CountStatus::Assigned || count.counter_id.as_deref() != Some(counter_id) {
        uow.abort().await;
        return Ok(Submitted::NotYours(count.counter_id));
    }
    let now = Utc::now();
    let now_bson = DateTime::from_millis(now.timestamp_millis());
    let updated = counts(outbox)
        .find_one_and_update(
            doc! { "_id": count_id, "status": "assigned", "counter_id": counter_id },
            doc! {
                "$set": {
                    "status": "completed",
                    "counter_id": counter_id,
                    "counted": i64::from(counted),
                    "counted_at": now_bson,
                },
                "$unset": { "open": "" },
            },
        )
        .return_document(ReturnDocument::After)
        .session(uow.session())
        .await?
        .ok_or_else(|| mongodb::error::Error::custom(format!("count {count_id} vanished")))?;

    let mut event = EventEnvelope::new(BinCounted {
        count_id: count.count_id.clone(),
        sku: count.sku,
        bin_id: count.bin_id.clone(),
        counted,
        counter_id: counter_id.to_string(),
        counted_at: now,
    });
    event.correlation_id = count.correlation_id.clone();
    event.causation_id = Some(count.raised_by_event_id.clone());
    uow.publish(&event).await?;
    uow.commit().await?;
    tracing::info!(
        count_id,
        bin_id = count.bin_id,
        sku = %count.sku,
        counted,
        counter_id,
        "Counted"
    );
    Ok(Submitted::Done(Box::new(updated)))
}

#[derive(Serialize)]
struct Summary {
    open: u64,
    assigned: u64,
    completed_last_hour: u64,
    variances_last_hour: u64,
    units_adjusted_down_last_hour: i64,
    units_adjusted_up_last_hour: i64,
    accuracy_last_hour: Option<f64>,
    oldest_open_secs: Option<i64>,
}

async fn summary(State(outbox): State<Outbox>) -> ApiResult<Summary> {
    let raw: Collection<Document> = outbox.database().collection("counts");
    let hour = seconds_ago(3600);
    let applied = raw
        .aggregate([
            doc! { "$match": { "counted_at": { "$gte": hour }, "variance": { "$ne": null } } },
            doc! { "$group": {
                "_id": null,
                "applied": { "$sum": 1 },
                "matched": { "$sum": { "$cond": [{ "$eq": ["$variance", 0] }, 1, 0] } },
                "down": { "$sum": { "$cond": [{ "$lt": ["$variance", 0] }, { "$toLong": { "$multiply": ["$variance", -1] } }, 0_i64] } },
                "up": { "$sum": { "$cond": [{ "$gt": ["$variance", 0] }, { "$toLong": "$variance" }, 0_i64] } },
            } },
        ])
        .await?
        .try_next()
        .await?;
    let number = |field: &str| {
        applied
            .as_ref()
            .and_then(|d| {
                d.get_i64(field)
                    .ok()
                    .or(d.get_i32(field).ok().map(i64::from))
            })
            .unwrap_or(0)
    };
    let (applied_count, matched) = (number("applied"), number("matched"));
    let oldest = counts(&outbox)
        .find_one(doc! { "open": true })
        .sort(doc! { "created_at": 1 })
        .await?;
    Ok(Json(Summary {
        open: raw.count_documents(doc! { "status": "open" }).await?,
        assigned: raw.count_documents(doc! { "status": "assigned" }).await?,
        completed_last_hour: raw
            .count_documents(doc! { "status": "completed", "counted_at": { "$gte": hour } })
            .await?,
        variances_last_hour: (applied_count - matched).max(0) as u64,
        units_adjusted_down_last_hour: number("down"),
        units_adjusted_up_last_hour: number("up"),
        accuracy_last_hour: (applied_count > 0).then(|| matched as f64 / applied_count as f64),
        oldest_open_secs: oldest
            .map(|c| (DateTime::now().timestamp_millis() - c.created_at.timestamp_millis()) / 1000),
    }))
}
