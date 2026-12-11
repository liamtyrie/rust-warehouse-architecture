//! Read-only HTTP API for dashboards: receipts, and the outbox. The dock's own routes (trucks,
//! cases, receiving) are in [`crate::dock`].

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use common_events::Sku;
use common_outbox::{Outbox, OutboxStats};
use common_runtime::api::{iso, seconds_ago, ApiResult, ListParams};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, DateTime, Document};
use mongodb::Database;
use serde::{Deserialize, Serialize};

pub fn routes(db: Database) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox))
        .route("/api/receipts/summary", get(summary))
        .route("/api/receipts/recent", get(recent))
        .with_state(db)
}

async fn outbox(State(db): State<Database>) -> ApiResult<OutboxStats> {
    Ok(Json(Outbox::new(db).stats().await?))
}

#[derive(Serialize)]
struct Summary {
    receipts: i64,
    units: i64,
    last_hour_receipts: i64,
    last_hour_units: i64,
    damaged_units: i64,
}

async fn summary(State(db): State<Database>) -> ApiResult<Summary> {
    let totals = |since: Option<DateTime>| {
        let db = db.clone();
        async move {
            let mut pipeline = Vec::new();
            if let Some(since) = since {
                pipeline.push(doc! { "$match": { "received_at": { "$gte": since } } });
            }
            pipeline.push(doc! { "$group": {
                "_id": null,
                "receipts": { "$sum": 1 },
                "units": { "$sum": { "$toLong": "$quantity" } },
                "damaged": { "$sum": { "$toLong": { "$ifNull": ["$damaged", 0] } } },
            } });
            let d = db
                .collection::<Document>("receipts")
                .aggregate(pipeline)
                .await?
                .try_next()
                .await?
                .unwrap_or_default();
            Ok::<_, mongodb::error::Error>((
                d.get_i32("receipts").map(i64::from).unwrap_or(0),
                d.get_i64("units").unwrap_or(0),
                d.get_i64("damaged").unwrap_or(0),
            ))
        }
    };
    let (receipts, units, damaged_units) = totals(None).await?;
    let (last_hour_receipts, last_hour_units, _) = totals(Some(seconds_ago(3600))).await?;
    Ok(Json(Summary {
        receipts,
        units,
        last_hour_receipts,
        last_hour_units,
        damaged_units,
    }))
}

/// A receipt as stored by the dock.
#[derive(Deserialize)]
struct StoredReceipt {
    #[serde(rename = "_id")]
    receipt_id: String,
    shipment_id: u64,
    sku: Sku,
    quantity: u32,
    #[serde(default)]
    damaged: u32,
    received_by: u64,
    received_at: DateTime,
    #[serde(default)]
    case_id: Option<String>,
    #[serde(default)]
    tote_id: Option<String>,
}

#[derive(Serialize)]
struct ReceiptRow {
    receipt_id: String,
    shipment_id: u64,
    sku: Sku,
    quantity: u32,
    damaged: u32,
    received_by: u64,
    received_at: String,
    case_id: Option<String>,
    tote_id: Option<String>,
}

async fn recent(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<ReceiptRow>> {
    let receipts: Vec<StoredReceipt> = db
        .collection::<StoredReceipt>("receipts")
        .find(doc! {})
        .sort(doc! { "received_at": -1 })
        .limit(params.limit(20))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        receipts
            .into_iter()
            .map(|r| ReceiptRow {
                receipt_id: r.receipt_id,
                shipment_id: r.shipment_id,
                sku: r.sku,
                quantity: r.quantity,
                damaged: r.damaged,
                received_by: r.received_by,
                received_at: iso(r.received_at),
                case_id: r.case_id,
                tote_id: r.tote_id,
            })
            .collect(),
    ))
}
