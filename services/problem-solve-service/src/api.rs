//! HTTP API: the case queue, and the one write in the dashboard: resolving a case.

use common_events::Sku;
use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common_events::problem_solve::{ProblemReason, ProblemResolved, ProblemSource, Resolution};
use common_events::EventEnvelope;
use common_outbox::{Outbox, OutboxError, OutboxStats};
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::Collection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::model::{Case, CaseStatus};

const REASONS: [ProblemReason; 4] = [
    ProblemReason::Damaged,
    ProblemReason::NoSpace,
    ProblemReason::NoCompatibleLocation,
    ProblemReason::UnknownProduct,
];
const RESOLUTIONS: [Resolution; 5] = [
    Resolution::Restow,
    Resolution::ReturnToVendor,
    Resolution::Liquidate,
    Resolution::Donate,
    Resolution::Dispose,
];

pub fn routes(outbox: Outbox) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/cases", get(list))
        .route("/api/cases/summary", get(summary))
        .route("/api/cases/{problem_id}/resolve", post(resolve))
        .with_state(outbox)
}

fn cases(outbox: &Outbox) -> Collection<Case> {
    outbox.database().collection("cases")
}

/// An enum's wire name (its serde `snake_case` form).
fn name<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

async fn outbox_stats(State(outbox): State<Outbox>) -> ApiResult<OutboxStats> {
    Ok(Json(outbox.stats().await?))
}

#[derive(Serialize)]
struct CaseRow {
    problem_id: String,
    status: CaseStatus,
    source: ProblemSource,
    reason: ProblemReason,
    detail: String,
    receipt_id: String,
    sku: Sku,
    quantity: u32,
    reported_at: String,
    resolution: Option<Resolution>,
    notes: Option<String>,
    resolved_at: Option<String>,
    split_from: Option<String>,
}

impl From<Case> for CaseRow {
    fn from(c: Case) -> Self {
        Self {
            problem_id: c.problem_id,
            status: c.status,
            source: c.source,
            reason: c.reason,
            detail: c.detail,
            receipt_id: c.receipt_id,
            sku: c.sku,
            quantity: c.quantity,
            reported_at: iso(c.reported_at),
            resolution: c.resolution,
            notes: c.notes,
            resolved_at: c.resolved_at.map(iso),
            split_from: c.split_from,
        }
    }
}

#[derive(Deserialize)]
struct ListParams {
    status: Option<CaseStatus>,
    /// Only cases for this SKU (what a scan station asks for).
    sku: Option<Sku>,
    limit: Option<i64>,
}

/// Open cases oldest first (the queue); resolved cases most recent first (the history).
async fn list(
    State(outbox): State<Outbox>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<CaseRow>> {
    let status = params.status.unwrap_or(CaseStatus::Open);
    let sort = match status {
        CaseStatus::Open => doc! { "reported_at": 1 },
        CaseStatus::Resolved => doc! { "resolved_at": -1 },
    };
    let mut filter = doc! { "status": to_bson(&status)? };
    if let Some(sku) = params.sku {
        filter.insert("sku", sku);
    }
    let found: Vec<Case> = cases(&outbox)
        .find(filter)
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(found.into_iter().map(CaseRow::from).collect()))
}

#[derive(Serialize)]
struct Summary {
    open_cases: u64,
    open_units: i64,
    open_by_reason: BTreeMap<String, u64>,
    resolved_last_24h: BTreeMap<String, u64>,
    oldest_open_secs: Option<i64>,
}

async fn summary(State(outbox): State<Outbox>) -> ApiResult<Summary> {
    let raw: Collection<Document> = outbox.database().collection("cases");

    let mut open_by_reason: BTreeMap<String, u64> = REASONS.iter().map(|r| (name(r), 0)).collect();
    let mut open_cases = 0;
    let mut open_units = 0;
    let mut cursor = raw
        .aggregate([
            doc! { "$match": { "status": "open" } },
            doc! { "$group": {
                "_id": "$reason",
                "cases": { "$sum": 1 },
                "units": { "$sum": { "$toLong": "$quantity" } },
            } },
        ])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        let n = d.get_i32("cases").unwrap_or(0) as u64;
        open_cases += n;
        open_units += d.get_i64("units").unwrap_or(0);
        if let Ok(reason) = d.get_str("_id") {
            open_by_reason.insert(reason.to_string(), n);
        }
    }

    let mut resolved_last_24h: BTreeMap<String, u64> =
        RESOLUTIONS.iter().map(|r| (name(r), 0)).collect();
    let mut cursor = raw
        .aggregate([
            doc! { "$match": { "status": "resolved", "resolved_at": { "$gte": seconds_ago(86_400) } } },
            doc! { "$group": { "_id": "$resolution", "cases": { "$sum": 1 } } },
        ])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        if let Ok(resolution) = d.get_str("_id") {
            resolved_last_24h.insert(
                resolution.to_string(),
                d.get_i32("cases").unwrap_or(0) as u64,
            );
        }
    }

    let oldest = cases(&outbox)
        .find_one(doc! { "status": "open" })
        .sort(doc! { "reported_at": 1 })
        .await?;
    Ok(Json(Summary {
        open_cases,
        open_units,
        open_by_reason,
        resolved_last_24h,
        oldest_open_secs: oldest.map(|c| {
            (DateTime::now().timestamp_millis() - c.reported_at.timestamp_millis()) / 1000
        }),
    }))
}

#[derive(Deserialize)]
struct ResolveRequest {
    resolution: Resolution,
    notes: Option<String>,
    /// How many of the case's units this decision covers; all of them if omitted. Resolving
    /// fewer splits them off into a resolved case of their own and leaves the rest open.
    quantity: Option<u32>,
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

enum Resolved {
    /// The case (or the part split off from it) as resolved.
    Done(Box<Case>),
    /// Not open: already resolved, or never existed.
    NotOpen,
    /// More units than the case has open.
    TooMany(u32),
}

/// Close an open case (or part of one) and publish `ProblemResolved`, in one transaction.
///
/// - 200 with the resolved case.
/// - 400 if `quantity` is 0 or more than the case has open.
/// - 404 for an unknown case, 409 if it's already resolved.
async fn resolve(
    State(outbox): State<Outbox>,
    Path(problem_id): Path<String>,
    Json(request): Json<ResolveRequest>,
) -> Response {
    if request.quantity == Some(0) {
        return error(StatusCode::BAD_REQUEST, "quantity must be at least 1");
    }
    // Two people acting on the same case at once write the same document, so one transaction
    // fails with a write conflict. Retrying it re-reads the case and decides again.
    let mut attempt = 0;
    let outcome = loop {
        attempt += 1;
        match try_resolve(&outbox, &problem_id, &request).await {
            Err(e) if e.is_transient() && attempt < 5 => continue,
            other => break other,
        }
    };
    match outcome {
        Ok(Resolved::Done(case)) => Json(CaseRow::from(*case)).into_response(),
        Ok(Resolved::TooMany(open)) => error(
            StatusCode::BAD_REQUEST,
            format!("the case has only {open} unit(s) open"),
        ),
        Ok(Resolved::NotOpen) => match cases(&outbox).find_one(doc! { "_id": &problem_id }).await {
            Ok(Some(_)) => error(StatusCode::CONFLICT, "case is already resolved"),
            Ok(None) => error(StatusCode::NOT_FOUND, format!("no case {problem_id}")),
            Err(e) => ApiError::from(e).into_response(),
        },
        Err(e) => ApiError::from(e).into_response(),
    }
}

async fn try_resolve(
    outbox: &Outbox,
    problem_id: &str,
    request: &ResolveRequest,
) -> Result<Resolved, OutboxError> {
    let notes = request
        .notes
        .as_ref()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    let resolved_at = chrono::Utc::now();
    let resolved_at_bson = DateTime::from_millis(resolved_at.timestamp_millis());
    let resolution = to_bson(&request.resolution).map_err(mongodb::error::Error::from)?;

    let mut uow = outbox.begin().await?;
    let Some(open) = cases(outbox)
        .find_one(doc! { "_id": problem_id, "status": "open" })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Resolved::NotOpen);
    };
    let quantity = request.quantity.unwrap_or(open.quantity);
    if quantity > open.quantity {
        uow.abort().await;
        return Ok(Resolved::TooMany(open.quantity));
    }

    // The filters include the quantity just read, so a concurrent change can't slip between
    // the read and the write: it shows up as a write conflict and the whole thing is retried.
    let unchanged = doc! { "_id": problem_id, "status": "open", "quantity": open.quantity as i64 };
    let case = if quantity == open.quantity {
        cases(outbox)
            .update_one(
                unchanged,
                doc! { "$set": {
                    "status": "resolved",
                    "resolution": resolution,
                    "notes": notes.clone(),
                    "resolved_at": resolved_at_bson,
                } },
            )
            .session(uow.session())
            .await?;
        Case {
            status: CaseStatus::Resolved,
            resolution: Some(request.resolution),
            notes: notes.clone(),
            resolved_at: Some(resolved_at_bson),
            ..open
        }
    } else {
        cases(outbox)
            .update_one(
                unchanged,
                doc! { "$inc": { "quantity": -i64::from(quantity) } },
            )
            .session(uow.session())
            .await?;
        let split = Case {
            problem_id: uuid::Uuid::new_v4().to_string(),
            status: CaseStatus::Resolved,
            quantity,
            resolution: Some(request.resolution),
            notes: notes.clone(),
            resolved_at: Some(resolved_at_bson),
            split_from: Some(open.problem_id.clone()),
            ..open
        };
        cases(outbox)
            .insert_one(&split)
            .session(uow.session())
            .await?;
        split
    };

    let mut event = EventEnvelope::new(ProblemResolved {
        problem_id: case.problem_id.clone(),
        resolution: request.resolution,
        receipt_id: case.receipt_id.clone(),
        sku: case.sku,
        quantity,
        notes,
        resolved_at,
    });
    event.correlation_id = case.correlation_id.clone();
    event.causation_id = Some(case.reported_event_id.clone());
    uow.publish(&event).await?;
    uow.commit().await?;

    tracing::info!(
        problem_id = case.problem_id,
        split_from = case.split_from,
        sku = %case.sku,
        quantity,
        resolution = ?request.resolution,
        "Case resolved"
    );
    Ok(Resolved::Done(Box::new(case)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dashboard matches on these exact strings.
    #[test]
    fn wire_names_match_the_dashboard_contract() {
        let reasons: Vec<String> = REASONS.iter().map(name).collect();
        assert_eq!(
            reasons,
            [
                "damaged",
                "no_space",
                "no_compatible_location",
                "unknown_product"
            ]
        );
        let resolutions: Vec<String> = RESOLUTIONS.iter().map(name).collect();
        assert_eq!(
            resolutions,
            [
                "restow",
                "return_to_vendor",
                "liquidate",
                "donate",
                "dispose"
            ]
        );
    }
}
