//! HTTP API: packers claim orders and pack them; dashboards read the queue.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use common_events::packing::{Carrier, OrderPacked, Package, PackedItem};
use common_events::EventEnvelope;
use common_outbox::{Outbox, OutboxError, OutboxStats};
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::options::ReturnDocument;
use mongodb::Collection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cartons::{self, Planned};
use crate::model::{JobStatus, PackJob, Product};

const ATTEMPTS: u32 = 5;

pub fn routes(outbox: Outbox) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/pack-jobs", get(list))
        .route("/api/pack-jobs/claim", post(claim))
        .route("/api/pack-jobs/{order_id}", get(one))
        .route("/api/pack-jobs/{order_id}/pack", post(pack))
        .route("/api/packing/summary", get(summary))
        .route("/api/packages/recent", get(recent))
        .with_state(outbox)
}

fn jobs(outbox: &Outbox) -> Collection<PackJob> {
    outbox.database().collection("pack_jobs")
}

fn products(outbox: &Outbox) -> Collection<Product> {
    outbox.database().collection("products")
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn random_digits(n: usize) -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..n)
        .map(|_| char::from(b'0' + rng.random_range(0..10_u8)))
        .collect()
}

fn package_id() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("PKG-{}", &id[..8])
}

/// The label's tracking number, in the carrier's style.
fn tracking_number(carrier: Carrier) -> String {
    match carrier {
        // Amazon Logistics' own "TBA" numbers.
        Carrier::Amazon => format!("TBA{}", random_digits(12)),
        Carrier::TwoPerson => format!("TP{}", random_digits(10)),
    }
}

async fn outbox_stats(State(outbox): State<Outbox>) -> ApiResult<OutboxStats> {
    Ok(Json(outbox.stats().await?))
}

// ── Rows ────────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct ItemRow {
    sku: u64,
    name: String,
    quantity: u32,
}

#[derive(Serialize)]
struct ToteItemRow {
    sku: u64,
    name: String,
    quantity: u32,
    tote_id: String,
}

#[derive(Serialize)]
struct PackageRow {
    package_id: Option<String>,
    carton: String,
    length_mm: u32,
    width_mm: u32,
    height_mm: u32,
    weight_g: u32,
    items: Vec<ItemRow>,
    fragile: bool,
    hazmat: bool,
    carrier: Carrier,
    tracking_number: Option<String>,
}

impl PackageRow {
    fn from_package(p: &Package, names: &HashMap<u64, String>) -> Self {
        Self {
            package_id: Some(p.package_id.clone()),
            carton: p.carton.clone(),
            length_mm: p.length_mm,
            width_mm: p.width_mm,
            height_mm: p.height_mm,
            weight_g: p.weight_g,
            items: items(&p.items, names),
            fragile: p.fragile,
            hazmat: p.hazmat,
            carrier: p.carrier,
            tracking_number: Some(p.tracking_number.clone()),
        }
    }
}

fn items(items: &[PackedItem], names: &HashMap<u64, String>) -> Vec<ItemRow> {
    items
        .iter()
        .map(|i| ItemRow {
            sku: i.sku,
            name: names.get(&i.sku).cloned().unwrap_or_default(),
            quantity: i.quantity,
        })
        .collect()
}

/// A planned package as a label would describe it (ids filled in later).
fn package(planned: &Planned, package_id: String, tracking_number: String) -> Package {
    Package {
        package_id,
        carton: planned.carton.to_string(),
        length_mm: planned.sides_mm[0] as u32,
        width_mm: planned.sides_mm[1] as u32,
        height_mm: planned.sides_mm[2] as u32,
        weight_g: planned.weight_g as u32,
        items: planned
            .items
            .iter()
            .map(|(sku, quantity)| PackedItem {
                sku: *sku,
                quantity: *quantity,
            })
            .collect(),
        fragile: planned.fragile,
        hazmat: planned.hazmat,
        carrier: planned.carrier,
        tracking_number,
    }
}

#[derive(Serialize)]
struct JobRow {
    order_id: String,
    status: JobStatus,
    totes: Vec<String>,
    items: Vec<ToteItemRow>,
    units: u32,
    picked_at: String,
    packer_id: Option<String>,
    claimed_at: Option<String>,
    packed_at: Option<String>,
    packages: Vec<PackageRow>,
}

impl JobRow {
    fn new(job: PackJob, packages: Vec<PackageRow>, names: &HashMap<u64, String>) -> Self {
        Self {
            items: job
                .items
                .iter()
                .map(|i| ToteItemRow {
                    sku: i.sku,
                    name: names.get(&i.sku).cloned().unwrap_or_default(),
                    quantity: i.quantity,
                    tote_id: i.tote_id.clone(),
                })
                .collect(),
            order_id: job.order_id,
            status: job.status,
            totes: job.totes,
            units: job.units,
            picked_at: iso(job.picked_at),
            packer_id: job.packer_id,
            claimed_at: job.claimed_at.map(iso),
            packed_at: job.packed_at.map(iso),
            packages,
        }
    }
}

async fn load_products(
    outbox: &Outbox,
    skus: Vec<u64>,
) -> Result<HashMap<u64, Product>, mongodb::error::Error> {
    let ids: Vec<i64> = skus.into_iter().map(|s| s as i64).collect();
    let found: Vec<Product> = products(outbox)
        .find(doc! { "_id": { "$in": ids } })
        .await?
        .try_collect()
        .await?;
    Ok(found.into_iter().map(|p| (p.sku, p)).collect())
}

fn names(products: &HashMap<u64, Product>) -> HashMap<u64, String> {
    products
        .iter()
        .map(|(sku, p)| (*sku, p.name.clone()))
        .collect()
}

/// The recommended packages for a job, or the SKU we know nothing about.
fn recommend(job: &PackJob, products: &HashMap<u64, Product>) -> Result<Vec<Planned>, u64> {
    let mut units = Vec::with_capacity(job.units as usize);
    for item in &job.items {
        let product = products.get(&item.sku).ok_or(item.sku)?;
        units.extend(std::iter::repeat_n(product.unit(), item.quantity as usize));
    }
    Ok(cartons::plan(units))
}

/// A job with its packages: the labelled ones once packed, else the recommendation.
async fn with_packages(outbox: &Outbox, job: PackJob) -> Result<JobRow, ApiError> {
    let found = load_products(outbox, job.items.iter().map(|i| i.sku).collect()).await?;
    let names = names(&found);
    let packages = if job.status == JobStatus::Packed {
        job.packages
            .iter()
            .map(|p| PackageRow::from_package(p, &names))
            .collect()
    } else {
        recommend(&job, &found)
            .unwrap_or_default()
            .iter()
            .map(|planned| {
                let p = package(planned, String::new(), String::new());
                PackageRow {
                    package_id: None,
                    tracking_number: None,
                    ..PackageRow::from_package(&p, &names)
                }
            })
            .collect()
    };
    Ok(JobRow::new(job, packages, &names))
}

// ── Reading ─────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ListParams {
    status: Option<JobStatus>,
    limit: Option<i64>,
}

async fn list(
    State(outbox): State<Outbox>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<JobRow>> {
    let status = params.status.unwrap_or(JobStatus::Waiting);
    let sort = match status {
        JobStatus::Packed => doc! { "packed_at": -1 },
        _ => doc! { "picked_at": 1 },
    };
    let found: Vec<PackJob> = jobs(&outbox)
        .find(doc! { "status": to_bson(&status)? })
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    let products = load_products(
        &outbox,
        found
            .iter()
            .flat_map(|j| j.items.iter().map(|i| i.sku))
            .collect(),
    )
    .await?;
    let names = names(&products);
    Ok(Json(
        found
            .into_iter()
            .map(|j| JobRow::new(j, Vec::new(), &names))
            .collect(),
    ))
}

async fn one(State(outbox): State<Outbox>, Path(order_id): Path<String>) -> Response {
    match jobs(&outbox).find_one(doc! { "_id": &order_id }).await {
        Ok(Some(job)) => match with_packages(&outbox, job).await {
            Ok(row) => Json(row).into_response(),
            Err(e) => e.into_response(),
        },
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            format!("nothing to pack for {order_id}"),
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Serialize)]
struct Summary {
    waiting_orders: u64,
    waiting_units: i64,
    packing: u64,
    active_packers: u64,
    orders_packed_last_minute: u64,
    packages_last_minute: i64,
    oldest_waiting_secs: Option<i64>,
    cartons_last_hour: HashMap<String, i64>,
}

async fn summary(State(outbox): State<Outbox>) -> ApiResult<Summary> {
    let raw: Collection<Document> = outbox.database().collection("pack_jobs");
    let number = |d: &Document, field: &str| {
        d.get_i64(field)
            .ok()
            .or(d.get_i32(field).ok().map(i64::from))
            .unwrap_or(0)
    };
    let waiting_units = raw
        .aggregate([
            doc! { "$match": { "status": "waiting" } },
            doc! { "$group": { "_id": null, "units": { "$sum": { "$toLong": "$units" } } } },
        ])
        .await?
        .try_next()
        .await?
        .map_or(0, |d| number(&d, "units"));
    let packages_last_minute = raw
        .aggregate([
            doc! { "$match": { "packed_at": { "$gte": seconds_ago(60) } } },
            doc! { "$group": { "_id": null, "n": { "$sum": { "$size": "$packages" } } } },
        ])
        .await?
        .try_next()
        .await?
        .map_or(0, |d| number(&d, "n"));
    let mut cartons_last_hour = HashMap::new();
    let mut cursor = raw
        .aggregate([
            doc! { "$match": { "packed_at": { "$gte": seconds_ago(3600) } } },
            doc! { "$unwind": "$packages" },
            doc! { "$group": { "_id": "$packages.carton", "n": { "$sum": 1 } } },
        ])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        if let Ok(code) = d.get_str("_id") {
            cartons_last_hour.insert(code.to_string(), number(&d, "n"));
        }
    }
    let oldest = jobs(&outbox)
        .find_one(doc! { "status": "waiting" })
        .sort(doc! { "picked_at": 1 })
        .await?;
    Ok(Json(Summary {
        waiting_orders: raw.count_documents(doc! { "status": "waiting" }).await?,
        waiting_units,
        packing: raw.count_documents(doc! { "status": "packing" }).await?,
        active_packers: raw
            .distinct("packer_id", doc! { "status": "packing" })
            .await?
            .len() as u64,
        orders_packed_last_minute: raw
            .count_documents(doc! { "packed_at": { "$gte": seconds_ago(60) } })
            .await?,
        packages_last_minute,
        oldest_waiting_secs: oldest
            .map(|j| (DateTime::now().timestamp_millis() - j.picked_at.timestamp_millis()) / 1000),
        cartons_last_hour,
    }))
}

#[derive(Serialize)]
struct RecentPackage {
    order_id: String,
    packer_id: String,
    packed_at: String,
    #[serde(flatten)]
    package: PackageRow,
}

#[derive(Deserialize)]
struct RecentParams {
    limit: Option<i64>,
}

async fn recent(
    State(outbox): State<Outbox>,
    Query(params): Query<RecentParams>,
) -> ApiResult<Vec<RecentPackage>> {
    let limit = params.limit.unwrap_or(20).clamp(1, 200);
    let found: Vec<PackJob> = jobs(&outbox)
        .find(doc! { "status": "packed" })
        .sort(doc! { "packed_at": -1 })
        .limit(limit)
        .await?
        .try_collect()
        .await?;
    let products = load_products(
        &outbox,
        found
            .iter()
            .flat_map(|j| j.items.iter().map(|i| i.sku))
            .collect(),
    )
    .await?;
    let names = names(&products);
    Ok(Json(
        found
            .iter()
            .flat_map(|job| {
                job.packages.iter().map(|p| RecentPackage {
                    order_id: job.order_id.clone(),
                    packer_id: job.packer_id.clone().unwrap_or_default(),
                    packed_at: job.packed_at.map(iso).unwrap_or_default(),
                    package: PackageRow::from_package(p, &names),
                })
            })
            .take(limit as usize)
            .collect(),
    ))
}

// ── Claiming and packing ────────────────────────────────────────────────────────────────────

fn valid_packer(packer_id: &str) -> Result<String, Response> {
    let packer_id = packer_id.trim();
    if packer_id.is_empty() || packer_id.len() > 64 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "packer_id must be 1 to 64 characters",
        ));
    }
    Ok(packer_id.to_string())
}

#[derive(Deserialize)]
struct PackerRequest {
    packer_id: String,
}

/// An order claimed this long ago and still not packed is offered to the next packer: whoever
/// had it has gone (it's longer than any break).
const CLAIM_TIMEOUT_MS: i64 = 45 * 60 * 1000;

/// Give a packer the oldest picked order, or the one they already have. An order someone
/// claimed over 45 minutes ago and hasn't packed is up for grabs again.
///
/// - 201 new, 200 resumed, 204 nothing to pack.
async fn claim(State(outbox): State<Outbox>, Json(request): Json<PackerRequest>) -> Response {
    let packer_id = match valid_packer(&request.packer_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = async {
        if let Some(mine) = jobs(&outbox)
            .find_one(doc! { "packer_id": &packer_id, "status": "packing" })
            .await?
        {
            return Ok::<_, mongodb::error::Error>(Some((StatusCode::OK, mine)));
        }
        // One document, updated atomically: two packers can't claim the same order.
        let stale = DateTime::from_millis(DateTime::now().timestamp_millis() - CLAIM_TIMEOUT_MS);
        let claimed = jobs(&outbox)
            .find_one_and_update(
                doc! { "$or": [
                    { "status": "waiting" },
                    // Claimed, but left: the packer went home mid-order.
                    { "status": "packing", "claimed_at": { "$lt": stale } },
                ] },
                doc! { "$set": {
                    "status": "packing",
                    "packer_id": &packer_id,
                    "claimed_at": DateTime::now(),
                } },
            )
            .sort(doc! { "picked_at": 1 })
            .return_document(ReturnDocument::After)
            .await?;
        Ok(claimed.map(|j| (StatusCode::CREATED, j)))
    }
    .await;
    match result {
        Ok(Some((status, job))) => match with_packages(&outbox, job).await {
            Ok(row) => (status, Json(row)).into_response(),
            Err(e) => e.into_response(),
        },
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

enum Packed {
    Done(Box<PackJob>),
    NotFound,
    /// Not claimed by this packer (unclaimed, or someone else's).
    NotYours(Option<String>),
    Repacked,
    UnknownProduct(u64),
}

/// Pack the order into the recommended cartons, print the labels (carrier and tracking number
/// per package) and publish `OrderPacked`, in one transaction.
///
/// - 200 with the packed job; 404 unknown; 409 already packed, or not claimed by this packer;
///   422 a product we can't size.
async fn pack(
    State(outbox): State<Outbox>,
    Path(order_id): Path<String>,
    Json(request): Json<PackerRequest>,
) -> Response {
    let packer_id = match valid_packer(&request.packer_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let mut attempt = 0;
    let outcome = loop {
        attempt += 1;
        match try_pack(&outbox, &order_id, &packer_id).await {
            Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                tokio::time::sleep(std::time::Duration::from_millis(20 * u64::from(attempt))).await
            }
            other => break other,
        }
    };
    match outcome {
        Ok(Packed::Done(job)) => match with_packages(&outbox, *job).await {
            Ok(row) => Json(row).into_response(),
            Err(e) => e.into_response(),
        },
        Ok(Packed::NotFound) => error(
            StatusCode::NOT_FOUND,
            format!("nothing to pack for {order_id}"),
        ),
        Ok(Packed::Repacked) => error(StatusCode::CONFLICT, "already packed"),
        Ok(Packed::NotYours(None)) => {
            error(StatusCode::CONFLICT, "claim this order before packing it")
        }
        Ok(Packed::NotYours(Some(other))) => error(
            StatusCode::CONFLICT,
            format!("{other} has this order now; claim another"),
        ),
        Ok(Packed::UnknownProduct(sku)) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("no size or weight for SKU {sku} yet; can't choose a carton"),
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

async fn try_pack(outbox: &Outbox, order_id: &str, packer_id: &str) -> Result<Packed, OutboxError> {
    let mut uow = outbox.begin().await?;
    let Some(job) = jobs(outbox)
        .find_one(doc! { "_id": order_id })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Packed::NotFound);
    };
    if job.status == JobStatus::Packed {
        uow.abort().await;
        return Ok(Packed::Repacked);
    }
    if job.status != JobStatus::Packing || job.packer_id.as_deref() != Some(packer_id) {
        uow.abort().await;
        return Ok(Packed::NotYours(job.packer_id));
    }
    let found = load_products(outbox, job.items.iter().map(|i| i.sku).collect()).await?;
    let planned = match recommend(&job, &found) {
        Ok(planned) => planned,
        Err(sku) => {
            uow.abort().await;
            return Ok(Packed::UnknownProduct(sku));
        }
    };
    let packages: Vec<Package> = planned
        .iter()
        .map(|p| package(p, package_id(), tracking_number(p.carrier)))
        .collect();

    let now = Utc::now();
    let now_bson = DateTime::from_millis(now.timestamp_millis());
    let packed = jobs(outbox)
        .find_one_and_update(
            doc! { "_id": order_id, "status": "packing", "packer_id": packer_id },
            doc! { "$set": {
                "status": "packed",
                "packer_id": packer_id,
                "packed_at": now_bson,
                "packages": to_bson(&packages).map_err(mongodb::error::Error::from)?,
            } },
        )
        .return_document(ReturnDocument::After)
        .session(uow.session())
        .await?
        .ok_or_else(|| mongodb::error::Error::custom(format!("pack job {order_id} vanished")))?;

    let mut event = EventEnvelope::new(OrderPacked {
        order_id: order_id.to_string(),
        packer_id: packer_id.to_string(),
        packages: packages.clone(),
        packed_at: now,
    });
    event.correlation_id = job.correlation_id.clone();
    event.causation_id = Some(job.picked_event_id.clone());
    uow.publish(&event).await?;
    uow.commit().await?;

    tracing::info!(
        order_id,
        packer_id,
        packages = packages.len(),
        cartons = ?packages.iter().map(|p| p.carton.as_str()).collect::<Vec<_>>(),
        "Packed"
    );
    Ok(Packed::Done(Box::new(packed)))
}
