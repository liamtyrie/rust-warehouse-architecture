//! HTTP API: placing orders (what a website's checkout would call) and reading them back.

use common_events::Sku;
use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use common_events::catalog::LARGE_APPLIANCE;
use common_events::inventory::{AllocatedLine, BinAllocation, Shortage};
use common_events::orders::{
    Address, DeliveryService, LineServices, OrderLine as EventLine, OrderPlaced,
};
use common_events::EventEnvelope;
use common_outbox::{Outbox, OutboxStats};
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::Collection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::catalog::is_duplicate_key;
use crate::model::{Order, OrderLine, OrderPackage, OrderStatus, ProductName, ReplacementStatus};

const MAX_LINES: usize = 50;
const MAX_QUANTITY: u32 = 1_000;
const STATUSES: [OrderStatus; 7] = [
    OrderStatus::Placed,
    OrderStatus::Backordered,
    OrderStatus::Allocated,
    OrderStatus::Picking,
    OrderStatus::Picked,
    OrderStatus::Packed,
    OrderStatus::Shipped,
];

pub fn routes(outbox: Outbox) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/orders", get(list).post(place))
        .route("/api/orders/summary", get(summary))
        .route("/api/orders/{order_id}", get(one))
        .with_state(outbox)
}

fn orders(outbox: &Outbox) -> Collection<Order> {
    outbox.database().collection("orders")
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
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
struct OrderRow {
    order_id: String,
    customer_id: String,
    status: OrderStatus,
    lines: Vec<OrderLine>,
    placed_at: String,
    allocation: Option<Vec<AllocatedLine>>,
    allocated_at: Option<String>,
    shortages: Option<Vec<Shortage>>,
    picker_id: Option<String>,
    tote_id: Option<String>,
    picked_at: Option<String>,
    totes: Vec<String>,
    replacements: Vec<ReplacementRow>,
    packages: Vec<OrderPackage>,
    packer_id: Option<String>,
    packed_at: Option<String>,
    shipped_at: Option<String>,
    delivery_address: Option<Address>,
}

#[derive(Serialize)]
struct ReplacementRow {
    replacement_id: String,
    sku: Sku,
    quantity: u32,
    status: ReplacementStatus,
    bins: Option<Vec<BinAllocation>>,
    updated_at: String,
}

impl From<Order> for OrderRow {
    fn from(o: Order) -> Self {
        Self {
            order_id: o.order_id,
            customer_id: o.customer_id,
            status: o.status,
            lines: o.lines,
            placed_at: iso(o.placed_at),
            allocation: o.allocation,
            allocated_at: o.allocated_at.map(iso),
            shortages: o.shortages,
            picker_id: o.picker_id,
            tote_id: o.tote_id,
            picked_at: o.picked_at.map(iso),
            totes: o.totes,
            packages: o.packages,
            packer_id: o.packer_id,
            packed_at: o.packed_at.map(iso),
            shipped_at: o.shipped_at.map(iso),
            delivery_address: o.delivery_address,
            replacements: {
                let mut rows: Vec<ReplacementRow> = o
                    .replacements
                    .into_iter()
                    .map(|(replacement_id, r)| ReplacementRow {
                        replacement_id,
                        sku: r.sku,
                        quantity: r.quantity,
                        status: r.status,
                        bins: r.bins,
                        updated_at: iso(r.updated_at),
                    })
                    .collect();
                rows.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
                rows
            },
        }
    }
}

#[derive(Deserialize)]
struct ListParams {
    status: Option<OrderStatus>,
    limit: Option<i64>,
}

/// Newest first, optionally one status only.
async fn list(
    State(outbox): State<Outbox>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<OrderRow>> {
    let filter = match params.status {
        Some(status) => doc! { "status": to_bson(&status)? },
        None => doc! {},
    };
    let found: Vec<Order> = orders(&outbox)
        .find(filter)
        .sort(doc! { "placed_at": -1 })
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(found.into_iter().map(OrderRow::from).collect()))
}

async fn one(State(outbox): State<Outbox>, Path(order_id): Path<String>) -> Response {
    match orders(&outbox).find_one(doc! { "_id": &order_id }).await {
        Ok(Some(order)) => Json(OrderRow::from(order)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no order {order_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Serialize)]
struct Summary {
    total: u64,
    by_status: BTreeMap<String, u64>,
    placed_last_minute: u64,
    allocated_last_minute: u64,
    oldest_waiting_secs: Option<i64>,
}

async fn summary(State(outbox): State<Outbox>) -> ApiResult<Summary> {
    let raw: Collection<Document> = outbox.database().collection("orders");
    let mut by_status: BTreeMap<String, u64> = STATUSES.iter().map(|s| (name(s), 0)).collect();
    let mut cursor = raw
        .aggregate([doc! { "$group": { "_id": "$status", "n": { "$sum": 1 } } }])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        if let Ok(status) = d.get_str("_id") {
            by_status.insert(status.to_string(), d.get_i32("n").unwrap_or(0) as u64);
        }
    }
    let oldest = orders(&outbox)
        .find_one(doc! { "status": { "$in": ["placed", "backordered"] } })
        .sort(doc! { "placed_at": 1 })
        .await?;
    Ok(Json(Summary {
        total: by_status.values().sum(),
        by_status,
        placed_last_minute: raw
            .count_documents(doc! { "placed_at": { "$gte": seconds_ago(60) } })
            .await?,
        allocated_last_minute: raw
            .count_documents(doc! { "allocated_at": { "$gte": seconds_ago(60) } })
            .await?,
        oldest_waiting_secs: oldest
            .map(|o| (DateTime::now().timestamp_millis() - o.placed_at.timestamp_millis()) / 1000),
    }))
}

#[derive(Deserialize)]
struct LineRequest {
    sku: Sku,
    quantity: u32,
    /// `installation` and/or `recycling`: large appliances only.
    #[serde(default)]
    services: Vec<DeliveryService>,
}

#[derive(Deserialize)]
struct PlaceRequest {
    /// Supplied by the client so a retried checkout doesn't create a second order.
    order_id: Option<String>,
    customer_id: Option<String>,
    lines: Vec<LineRequest>,
    /// Where to deliver. Optional, so older clients keep working.
    #[serde(default)]
    address: Option<Address>,
}

/// Tidy an address and check its postcode looks like a UK one (`TS5 6AB`, `NE1 4XY`...).
fn clean_address(address: Address) -> Result<Address, String> {
    let tidy = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let compact: String = address
        .postcode
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_uppercase();
    // A postcode is plain letters and digits. Checking that first also makes the split below
    // safe: on ASCII, a byte index is a character index (`É` would otherwise be cut in half).
    if compact.is_empty() || !compact.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("{:?} isn't a UK postcode", address.postcode));
    }
    let (outward, inward) = compact.split_at(compact.len().saturating_sub(3));
    let inward_ok = {
        let c: Vec<char> = inward.chars().collect();
        c.len() == 3 && c[0].is_ascii_digit() && c[1..].iter().all(|c| c.is_ascii_alphabetic())
    };
    let outward_ok = (2..=4).contains(&outward.len())
        && outward.starts_with(|c: char| c.is_ascii_alphabetic())
        && outward.chars().any(|c| c.is_ascii_digit())
        && outward.chars().all(|c| c.is_ascii_alphanumeric());
    if !inward_ok || !outward_ok {
        return Err(format!("{:?} isn't a UK postcode", address.postcode));
    }
    let address = Address {
        name: tidy(&address.name),
        line1: tidy(&address.line1),
        town: tidy(&address.town),
        postcode: format!("{outward} {inward}"),
    };
    if address.line1.is_empty() || address.town.is_empty() {
        return Err("an address needs line1 and town".into());
    }
    if [&address.name, &address.line1, &address.town]
        .iter()
        .any(|s| s.len() > 100)
    {
        return Err("address fields are at most 100 characters".into());
    }
    Ok(address)
}

/// Validate, then write the order and `OrderPlaced` in one transaction.
///
/// - 201 with the order when it's new.
/// - 200 with the existing order if `order_id` was already used (a retried checkout).
/// - 400 for a malformed order, 422 for SKUs the catalog doesn't know.
async fn place(State(outbox): State<Outbox>, Json(request): Json<PlaceRequest>) -> Response {
    if request.lines.is_empty() || request.lines.len() > MAX_LINES {
        return error(
            StatusCode::BAD_REQUEST,
            format!("an order needs 1 to {MAX_LINES} lines"),
        );
    }
    if let Some(bad) = request
        .lines
        .iter()
        .find(|l| l.quantity == 0 || l.quantity > MAX_QUANTITY)
    {
        return error(
            StatusCode::BAD_REQUEST,
            format!("sku {}: quantity must be 1 to {MAX_QUANTITY}", bad.sku),
        );
    }
    // Lines for the same SKU are merged into one, so the limit applies to the total too.
    let mut totals: HashMap<Sku, u32> = HashMap::new();
    for line in &request.lines {
        *totals.entry(line.sku).or_default() += line.quantity;
    }
    if let Some((sku, total)) = totals.iter().find(|(_, total)| **total > MAX_QUANTITY) {
        return error(
            StatusCode::BAD_REQUEST,
            format!("sku {sku}: {total} units across its lines; at most {MAX_QUANTITY}"),
        );
    }
    let order_id = match request.order_id.map(|id| id.trim().to_string()) {
        Some(id) if id.is_empty() || id.len() > 64 => {
            return error(
                StatusCode::BAD_REQUEST,
                "order_id must be 1 to 64 characters",
            )
        }
        Some(id) => id,
        None => uuid::Uuid::new_v4().to_string(),
    };

    let address = match request.address.map(clean_address).transpose() {
        Ok(address) => address,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };

    if let Ok(Some(existing)) = orders(&outbox).find_one(doc! { "_id": &order_id }).await {
        return Json(OrderRow::from(existing)).into_response();
    }

    match try_place(
        &outbox,
        order_id.clone(),
        request.customer_id,
        request.lines,
        address,
    )
    .await
    {
        Ok(Ok(order)) => (StatusCode::CREATED, Json(OrderRow::from(order))).into_response(),
        Ok(Err(Rejected::Unknown(unknown))) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("unknown sku(s): {unknown:?}"),
        ),
        Ok(Err(Rejected::NoServices(skus))) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "installation and recycling are only offered on large appliances, not sku(s) {skus:?}"
            ),
        ),
        // Two identical checkouts raced; the other one won.
        Err(PlaceError::Duplicate) => {
            match orders(&outbox).find_one(doc! { "_id": &order_id }).await {
                Ok(Some(existing)) => Json(OrderRow::from(existing)).into_response(),
                Ok(None) => error(StatusCode::CONFLICT, "order is being placed, retry"),
                Err(e) => ApiError::from(e).into_response(),
            }
        }
        Err(PlaceError::Other(e)) => e.into_response(),
    }
}

enum PlaceError {
    Duplicate,
    Other(ApiError),
}

impl<E: Into<ApiError>> From<E> for PlaceError {
    fn from(e: E) -> Self {
        PlaceError::Other(e.into())
    }
}

/// Why an order was turned down.
enum Rejected {
    /// SKUs the catalog doesn't know.
    Unknown(Vec<Sku>),
    /// Delivery services asked for on products that aren't large appliances.
    NoServices(Vec<Sku>),
}

async fn try_place(
    outbox: &Outbox,
    order_id: String,
    customer_id: Option<String>,
    requested: Vec<LineRequest>,
    address: Option<Address>,
) -> Result<Result<Order, Rejected>, PlaceError> {
    // One line per SKU, in the order first seen; services asked for on any of its lines.
    let mut lines: Vec<(Sku, u32)> = Vec::new();
    let mut services: HashMap<Sku, Vec<DeliveryService>> = HashMap::new();
    for line in requested {
        match lines.iter_mut().find(|(sku, _)| *sku == line.sku) {
            Some((_, quantity)) => *quantity += line.quantity,
            None => lines.push((line.sku, line.quantity)),
        }
        if !line.services.is_empty() {
            let chosen = services.entry(line.sku).or_default();
            chosen.extend(line.services);
            chosen.sort();
            chosen.dedup();
        }
    }

    let skus: Vec<Sku> = lines.iter().map(|(sku, _)| *sku).collect();
    let products: HashMap<Sku, ProductName> = outbox
        .database()
        .collection::<ProductName>("products")
        .find(doc! { "_id": { "$in": skus } })
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|p| (p.sku, p))
        .collect();
    let names: HashMap<Sku, String> = products
        .iter()
        .map(|(sku, p)| (*sku, p.name.clone()))
        .collect();
    let unknown: Vec<Sku> = lines
        .iter()
        .map(|(sku, _)| *sku)
        .filter(|sku| !names.contains_key(sku))
        .collect();
    if !unknown.is_empty() {
        return Ok(Err(Rejected::Unknown(unknown)));
    }
    let mut not_appliances: Vec<Sku> = services
        .keys()
        .copied()
        .filter(|sku| products[sku].category.as_deref() != Some(LARGE_APPLIANCE))
        .collect();
    if !not_appliances.is_empty() {
        not_appliances.sort_unstable();
        return Ok(Err(Rejected::NoServices(not_appliances)));
    }

    let placed_at = chrono::Utc::now();
    let event = EventEnvelope::new(OrderPlaced {
        order_id: order_id.clone(),
        customer_id: customer_id
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| "guest".to_string()),
        lines: lines
            .iter()
            .map(|(sku, quantity)| EventLine {
                sku: *sku,
                quantity: *quantity,
            })
            .collect(),
        placed_at,
        services: lines
            .iter()
            .filter_map(|(sku, _)| {
                services.get(sku).map(|s| LineServices {
                    sku: *sku,
                    services: s.clone(),
                })
            })
            .collect(),
        delivery_address: address.clone(),
    });
    let now = DateTime::from_millis(placed_at.timestamp_millis());
    let order = Order {
        order_id,
        customer_id: event.payload.customer_id.clone(),
        status: OrderStatus::Placed,
        lines: lines
            .iter()
            .map(|(sku, quantity)| OrderLine {
                sku: *sku,
                quantity: *quantity,
                name: names[sku].clone(),
                services: services.get(sku).cloned().unwrap_or_default(),
            })
            .collect(),
        placed_at: now,
        allocation: None,
        allocated_at: None,
        shortages: None,
        correlation_id: event.correlation_id.clone(),
        updated_at: now,
        picker_id: None,
        tote_id: None,
        picked_at: None,
        totes: Vec::new(),
        replacements: Default::default(),
        packages: Vec::new(),
        packer_id: None,
        packed_at: None,
        shipped_at: None,
        delivery_address: address,
    };

    let mut uow = outbox.begin().await?;
    match orders(outbox)
        .insert_one(&order)
        .session(uow.session())
        .await
    {
        Ok(_) => {}
        Err(e) if is_duplicate_key(&e) => {
            uow.abort().await;
            return Err(PlaceError::Duplicate);
        }
        Err(e) => return Err(e.into()),
    }
    uow.publish(&event).await?;
    uow.commit().await?;

    tracing::info!(
        order_id = order.order_id,
        lines = order.lines.len(),
        "Order placed"
    );
    Ok(Ok(order))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(postcode: &str) -> Address {
        Address {
            name: " Jo  Bloggs ".into(),
            line1: "12 High Street".into(),
            town: "Stockton-on-Tees".into(),
            postcode: postcode.into(),
        }
    }

    #[test]
    fn postcodes_are_checked_and_tidied() {
        let ok = clean_address(address("ts18 1ab")).unwrap();
        assert_eq!(ok.postcode, "TS18 1AB");
        assert_eq!(ok.name, "Jo Bloggs");
        assert_eq!(
            clean_address(address("NE16AB")).unwrap().postcode,
            "NE1 6AB"
        );
        assert_eq!(
            clean_address(address("dh1 3le")).unwrap().postcode,
            "DH1 3LE"
        );
        for bad in [
            "",
            "TS5",
            "12345",
            "TS5 AAB",
            "T 6AB",
            "TS5Q 6AB!",
            "xé12",
            "TS5 6ÀB",
            "NE1 6A\u{0}",
        ] {
            assert!(clean_address(address(bad)).is_err(), "{bad}");
        }
    }

    /// The dashboard matches on these exact strings.
    #[test]
    fn status_wire_names() {
        let names: Vec<String> = STATUSES.iter().map(name).collect();
        assert_eq!(
            names,
            [
                "placed",
                "backordered",
                "allocated",
                "picking",
                "picked",
                "packed",
                "shipped"
            ]
        );
    }
}
