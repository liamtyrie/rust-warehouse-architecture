//! Read-only HTTP API for dashboards: stock levels, recent movements and backorders.

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use common_events::Sku;
use common_outbox::{Outbox, OutboxStats};
use common_runtime::api::{iso, seconds_ago, ApiResult, ListParams};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, Document};
use mongodb::Database;
use serde::Serialize;

use crate::allocation::{AllocationRequest, Replacement};
use crate::model::{LedgerEntry, SkuStock};

pub fn routes(db: Database) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox))
        .route("/api/stock/summary", get(summary))
        .route("/api/stock", get(stock))
        .route("/api/movements/recent", get(movements))
        .route("/api/backorders", get(backorders))
        .route("/api/replacements", get(replacements))
        .route("/api/bins/{bin_id}/stock", get(bin_stock))
        .with_state(db)
}

async fn outbox(State(db): State<Database>) -> ApiResult<OutboxStats> {
    Ok(Json(Outbox::new(db).stats().await?))
}

#[derive(Serialize)]
struct Summary {
    skus: u64,
    units: i64,
    reserved_units: i64,
    bins_occupied: u64,
    movements_last_minute: u64,
    backordered_orders: u64,
    /// Bin/SKU pairs held for a count.
    bins_on_hold: u64,
    /// Short-picked units with no stock yet to reserve again.
    replacements_waiting: u64,
}

async fn summary(State(db): State<Database>) -> ApiResult<Summary> {
    let in_stock = doc! { "on_hand": { "$gt": 0 } };
    let totals = db
        .collection::<Document>("sku_stock")
        .aggregate([doc! { "$group": {
            "_id": null,
            "units": { "$sum": "$on_hand" },
            "reserved": { "$sum": { "$ifNull": ["$reserved", 0_i64] } },
        } }])
        .await?
        .try_next()
        .await?;
    let total = |field| {
        totals
            .as_ref()
            .and_then(|d| d.get_i64(field).ok())
            .unwrap_or(0)
    };
    Ok(Json(Summary {
        skus: db
            .collection::<Document>("sku_stock")
            .count_documents(in_stock.clone())
            .await?,
        units: total("units"),
        reserved_units: total("reserved"),
        bins_occupied: db
            .collection::<Document>("bin_stock")
            .aggregate([
                doc! { "$match": in_stock },
                doc! { "$group": { "_id": "$bin_id" } },
                doc! { "$count": "bins" },
            ])
            .await?
            .try_next()
            .await?
            .and_then(|d| d.get_i32("bins").ok())
            .unwrap_or(0) as u64,
        movements_last_minute: db
            .collection::<Document>("ledger")
            .count_documents(doc! { "occurred_at": { "$gte": seconds_ago(60) } })
            .await?,
        backordered_orders: db
            .collection::<Document>("allocations")
            .count_documents(doc! { "status": "pending" })
            .await?,
        bins_on_hold: db
            .collection::<Document>("bin_stock")
            .count_documents(doc! { "holds": { "$gt": 0 } })
            .await?,
        replacements_waiting: db
            .collection::<Document>("replacements")
            .count_documents(doc! { "status": "pending" })
            .await?,
    }))
}

#[derive(Serialize)]
struct StockRow {
    sku: Sku,
    on_hand: i64,
    reserved: i64,
    bins: u64,
    updated_at: String,
}

/// SKUs in stock, largest first. `q` filters by SKU prefix.
async fn stock(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<StockRow>> {
    let mut filter = doc! { "on_hand": { "$gt": 0 } };
    if let Some(q) = params
        .query()
        .filter(|q| q.chars().all(|c| c.is_ascii_alphanumeric()))
    {
        // A prefix match on the id itself, so the index does the work.
        filter.insert(
            "_id",
            doc! { "$regex": format!("^{}", q.to_ascii_uppercase()) },
        );
    }
    let skus: Vec<SkuStock> = db
        .collection::<SkuStock>("sku_stock")
        .find(filter)
        .sort(doc! { "on_hand": -1 })
        .limit(params.limit(50))
        .await?
        .try_collect()
        .await?;

    // How many bins hold each of these SKUs.
    let ids: Vec<Sku> = skus.iter().map(|s| s.sku).collect();
    let mut bins = std::collections::HashMap::new();
    let mut cursor = db
        .collection::<Document>("bin_stock")
        .aggregate([
            doc! { "$match": { "sku": { "$in": ids }, "on_hand": { "$gt": 0 } } },
            doc! { "$group": { "_id": "$sku", "bins": { "$sum": 1 } } },
        ])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        if let (Some(sku), Ok(n)) = (
            d.get_str("_id").ok().and_then(|s| s.parse::<Sku>().ok()),
            d.get_i32("bins"),
        ) {
            bins.insert(sku, n as u64);
        }
    }

    Ok(Json(
        skus.into_iter()
            .map(|s| StockRow {
                bins: bins.get(&s.sku).copied().unwrap_or(0),
                sku: s.sku,
                on_hand: s.on_hand,
                reserved: s.reserved,
                updated_at: iso(s.updated_at),
            })
            .collect(),
    ))
}

#[derive(Serialize)]
struct MovementRow {
    movement_id: String,
    sku: Sku,
    bin_id: String,
    delta: i64,
    reason: common_events::inventory::MovementReason,
    sku_on_hand_after: i64,
    occurred_at: String,
}

async fn movements(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<MovementRow>> {
    let entries: Vec<LedgerEntry> = db
        .collection::<LedgerEntry>("ledger")
        .find(doc! {})
        .sort(doc! { "occurred_at": -1 })
        .limit(params.limit(20))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        entries
            .into_iter()
            .map(|e| MovementRow {
                movement_id: e.movement_id,
                sku: e.sku,
                bin_id: e.bin_id,
                delta: e.delta,
                reason: e.reason,
                sku_on_hand_after: e.sku_on_hand_after,
                occurred_at: iso(e.occurred_at),
            })
            .collect(),
    ))
}

#[derive(Serialize)]
struct BackorderLine {
    sku: Sku,
    quantity: u32,
}

#[derive(Serialize)]
struct BackorderRow {
    order_id: String,
    lines: Vec<BackorderLine>,
    placed_at: String,
}

/// Orders waiting for stock, oldest first.
async fn backorders(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<BackorderRow>> {
    let waiting: Vec<AllocationRequest> = db
        .collection::<AllocationRequest>("allocations")
        .find(doc! { "status": "pending" })
        .sort(doc! { "placed_at": 1 })
        .limit(params.limit(50))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        waiting
            .into_iter()
            .map(|r| BackorderRow {
                order_id: r.order_id,
                lines: r
                    .lines
                    .into_iter()
                    .map(|l| BackorderLine {
                        sku: l.sku,
                        quantity: l.quantity,
                    })
                    .collect(),
                placed_at: iso(r.placed_at),
            })
            .collect(),
    ))
}

#[derive(Serialize)]
struct ReplacementRow {
    replacement_id: String,
    order_id: String,
    sku: Sku,
    quantity: u32,
    short_bin_id: String,
    requested_at: String,
}

/// Short-picked units waiting for stock, oldest first.
async fn replacements(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<ReplacementRow>> {
    let waiting: Vec<Replacement> = db
        .collection::<Replacement>("replacements")
        .find(doc! { "status": "pending" })
        .sort(doc! { "requested_at": 1 })
        .limit(params.limit(50))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        waiting
            .into_iter()
            .map(|r| ReplacementRow {
                replacement_id: r.replacement_id,
                order_id: r.order_id,
                sku: r.sku,
                quantity: r.quantity,
                short_bin_id: r.short_bin_id,
                requested_at: iso(r.requested_at),
            })
            .collect(),
    ))
}

#[derive(Serialize)]
struct BinStockRow {
    sku: Sku,
    on_hand: i64,
    reserved: i64,
    holds: i64,
}

/// What the books say is in one bin.
async fn bin_stock(
    State(db): State<Database>,
    Path(bin_id): Path<String>,
) -> ApiResult<Vec<BinStockRow>> {
    let rows: Vec<Document> = db
        .collection::<Document>("bin_stock")
        .find(doc! { "bin_id": &bin_id })
        .sort(doc! { "sku": 1 })
        .await?
        .try_collect()
        .await?;
    let number = |d: &Document, field: &str| {
        d.get_i64(field)
            .or_else(|_| d.get_i32(field).map(i64::from))
            .unwrap_or(0)
    };
    Ok(Json(
        rows.iter()
            .filter_map(|d| {
                Some(BinStockRow {
                    sku: d.get_str("sku").ok()?.parse().ok()?,
                    on_hand: number(d, "on_hand"),
                    reserved: number(d, "reserved"),
                    holds: number(d, "holds"),
                })
            })
            .collect(),
    ))
}
