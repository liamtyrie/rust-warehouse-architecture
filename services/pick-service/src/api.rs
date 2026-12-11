//! HTTP API: pickers claim pick lists and confirm picks; dashboards read progress.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use common_events::picking::{ItemPicked, OrderPicked, OrderPickingStarted, PickShorted, ToteItem};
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

use crate::model::{ListOrder, ListStatus, OrderStatus, PickList, PickOrder, PickTask, TaskStatus};

/// Orders per pick list by default: one tote each on the cart.
const DEFAULT_ORDERS: u32 = 8;
const MAX_ORDERS: u32 = 20;
/// Stop adding orders once a list has this many bin visits.
const MAX_TASKS: u32 = 30;
/// Attempts for a transaction that hits a write conflict (two pickers, same orders).
const ATTEMPTS: u32 = 8;

/// Wait before retrying a conflicted transaction. The winner is usually still committing, so
/// retrying at once just conflicts again; random jitter stops the losers colliding with each
/// other in lockstep.
async fn backoff(attempt: u32) {
    use rand::RngExt;
    let millis = rand::rng().random_range(5..=25) * u64::from(attempt);
    tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
}

pub fn routes(outbox: Outbox) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox_stats))
        .route("/api/pick-lists", get(list).post(claim))
        .route("/api/pick-lists/{pick_list_id}", get(one))
        .route("/api/pick-lists/{pick_list_id}/picks", post(pick))
        .route("/api/picking/summary", get(summary))
        .route("/api/picks/recent", get(recent))
        .with_state(outbox)
}

fn tasks(outbox: &Outbox) -> Collection<PickTask> {
    outbox.database().collection("pick_tasks")
}
fn orders(outbox: &Outbox) -> Collection<PickOrder> {
    outbox.database().collection("pick_orders")
}
fn lists(outbox: &Outbox) -> Collection<PickList> {
    outbox.database().collection("pick_lists")
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn short_id(prefix: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("{prefix}-{}", &id[..8])
}

async fn outbox_stats(State(outbox): State<Outbox>) -> ApiResult<OutboxStats> {
    Ok(Json(outbox.stats().await?))
}

// ── Reading ─────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct TaskRow {
    task_id: String,
    order_id: String,
    tote_id: String,
    sku: Sku,
    bin_id: String,
    quantity: u32,
    status: TaskStatus,
    found: Option<u32>,
    replacement_id: Option<String>,
    picked_at: Option<String>,
    sequence: i64,
}

impl From<PickTask> for TaskRow {
    fn from(t: PickTask) -> Self {
        Self {
            task_id: t.task_id,
            order_id: t.order_id,
            tote_id: t.tote_id.unwrap_or_default(),
            sku: t.sku,
            bin_id: t.bin_id,
            quantity: t.quantity,
            status: t.status,
            found: t.found,
            replacement_id: t.replacement_id,
            picked_at: t.picked_at.map(iso),
            sequence: t.sequence,
        }
    }
}

#[derive(Serialize)]
struct ListRow {
    pick_list_id: String,
    picker_id: String,
    status: ListStatus,
    orders: Vec<ListOrder>,
    tasks_total: u32,
    tasks_picked: u32,
    tasks_short: u32,
    units_total: u32,
    units_picked: u32,
    units_short: u32,
    created_at: String,
    completed_at: Option<String>,
    tasks: Vec<TaskRow>,
}

impl ListRow {
    fn new(l: PickList, tasks: Vec<PickTask>) -> Self {
        Self {
            pick_list_id: l.pick_list_id,
            picker_id: l.picker_id,
            status: l.status,
            orders: l.orders,
            tasks_total: l.tasks_total,
            tasks_picked: l.tasks_picked,
            tasks_short: l.tasks_short,
            units_total: l.units_total,
            units_picked: l.units_picked,
            units_short: l.units_short,
            created_at: iso(l.created_at),
            completed_at: l.completed_at.map(iso),
            tasks: tasks.into_iter().map(TaskRow::from).collect(),
        }
    }
}

async fn with_tasks(outbox: &Outbox, list: PickList) -> Result<ListRow, ApiError> {
    let found: Vec<PickTask> = tasks(outbox)
        .find(doc! { "pick_list_id": &list.pick_list_id })
        .sort(doc! { "sequence": 1, "_id": 1 })
        .await?
        .try_collect()
        .await?;
    Ok(ListRow::new(list, found))
}

#[derive(Deserialize)]
struct ListParams {
    status: Option<ListStatus>,
    limit: Option<i64>,
}

/// Active lists oldest first; completed ones most recently completed first. Without tasks.
async fn list(
    State(outbox): State<Outbox>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<ListRow>> {
    let status = params.status.unwrap_or(ListStatus::Active);
    let sort = match status {
        ListStatus::Active => doc! { "created_at": 1 },
        ListStatus::Completed => doc! { "completed_at": -1 },
    };
    let found: Vec<PickList> = lists(&outbox)
        .find(doc! { "status": to_bson(&status).map_err(mongodb::error::Error::from)? })
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        found
            .into_iter()
            .map(|l| ListRow::new(l, Vec::new()))
            .collect(),
    ))
}

async fn one(State(outbox): State<Outbox>, Path(pick_list_id): Path<String>) -> Response {
    match lists(&outbox).find_one(doc! { "_id": &pick_list_id }).await {
        Ok(Some(list)) => match with_tasks(&outbox, list).await {
            Ok(row) => Json(row).into_response(),
            Err(e) => e.into_response(),
        },
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            format!("no pick list {pick_list_id}"),
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Serialize)]
struct Summary {
    waiting_orders: u64,
    waiting_units: i64,
    active_lists: u64,
    active_pickers: u64,
    units_picked_last_minute: i64,
    orders_picked_last_minute: u64,
    oldest_waiting_secs: Option<i64>,
    short_orders: u64,
    awaiting_stock: u64,
    shorts_last_hour: u64,
    units_short_last_hour: i64,
}

async fn summary(State(outbox): State<Outbox>) -> ApiResult<Summary> {
    let db = outbox.database();
    let raw_orders: Collection<Document> = db.collection("pick_orders");
    let raw_lists: Collection<Document> = db.collection("pick_lists");
    let raw_tasks: Collection<Document> = db.collection("pick_tasks");
    let sum = |d: Option<Document>, field: &str| d.and_then(|d| d.get_i64(field).ok()).unwrap_or(0);

    let waiting_units = sum(
        raw_orders
            .aggregate([
                doc! { "$match": { "status": "waiting" } },
                doc! { "$group": { "_id": null, "units": { "$sum": { "$toLong": "$units" } } } },
            ])
            .await?
            .try_next()
            .await?,
        "units",
    );
    let units_picked_last_minute = sum(
        raw_tasks
            .aggregate([
                doc! { "$match": {
                    "status": { "$in": ["picked", "short"] },
                    "picked_at": { "$gte": seconds_ago(60) },
                } },
                doc! { "$group": { "_id": null, "units": {
                    "$sum": { "$toLong": { "$ifNull": ["$found", "$quantity"] } }
                } } },
            ])
            .await?
            .try_next()
            .await?,
        "units",
    );
    let units_short_last_hour = sum(
        raw_tasks
            .aggregate([
                doc! { "$match": { "status": "short", "picked_at": { "$gte": seconds_ago(3600) } } },
                doc! { "$group": { "_id": null, "units": {
                    "$sum": { "$toLong": { "$subtract": ["$quantity", "$found"] } }
                } } },
            ])
            .await?
            .try_next()
            .await?,
        "units",
    );
    let active_pickers = raw_lists
        .distinct("picker_id", doc! { "status": "active" })
        .await?
        .len() as u64;
    let oldest = orders(&outbox)
        .find_one(doc! { "status": "waiting" })
        .sort(doc! { "allocated_at": 1 })
        .await?;

    Ok(Json(Summary {
        waiting_orders: raw_orders
            .count_documents(doc! { "status": "waiting" })
            .await?,
        waiting_units,
        active_lists: raw_lists
            .count_documents(doc! { "status": "active" })
            .await?,
        active_pickers,
        units_picked_last_minute,
        orders_picked_last_minute: raw_orders
            .count_documents(doc! { "picked_at": { "$gte": seconds_ago(60) } })
            .await?,
        oldest_waiting_secs: oldest.map(|o| {
            (DateTime::now().timestamp_millis() - o.allocated_at.timestamp_millis()) / 1000
        }),
        short_orders: raw_orders
            .count_documents(doc! { "pending_replacements": { "$gt": 0 } })
            .await?,
        awaiting_stock: raw_orders
            .count_documents(doc! { "pending_replacements": { "$gt": 0 }, "awaiting_stock": true })
            .await?,
        shorts_last_hour: raw_tasks
            .count_documents(doc! { "status": "short", "picked_at": { "$gte": seconds_ago(3600) } })
            .await?,
        units_short_last_hour,
    }))
}

#[derive(Serialize)]
struct RecentPick {
    task_id: String,
    pick_list_id: String,
    picker_id: String,
    order_id: String,
    tote_id: String,
    sku: Sku,
    bin_id: String,
    quantity: u32,
    status: TaskStatus,
    found: Option<u32>,
    picked_at: String,
}

#[derive(Deserialize)]
struct RecentParams {
    limit: Option<i64>,
}

async fn recent(
    State(outbox): State<Outbox>,
    Query(params): Query<RecentParams>,
) -> ApiResult<Vec<RecentPick>> {
    let found: Vec<PickTask> = tasks(&outbox)
        .find(doc! { "status": { "$in": ["picked", "short"] } })
        .sort(doc! { "picked_at": -1 })
        .limit(params.limit.unwrap_or(20).clamp(1, 200))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        found
            .into_iter()
            .map(|t| RecentPick {
                task_id: t.task_id,
                pick_list_id: t.pick_list_id.unwrap_or_default(),
                picker_id: t.picker_id.unwrap_or_default(),
                order_id: t.order_id,
                tote_id: t.tote_id.unwrap_or_default(),
                sku: t.sku,
                bin_id: t.bin_id,
                quantity: t.quantity,
                status: t.status,
                found: t.found,
                picked_at: t.picked_at.map(iso).unwrap_or_default(),
            })
            .collect(),
    ))
}

// ── Claiming a pick list ────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ClaimRequest {
    picker_id: String,
    max_orders: Option<u32>,
}

enum Claimed {
    /// The picker already had a list in progress.
    Resumed(PickList),
    New(PickList),
    NothingToPick,
}

/// Give a picker their next round: the oldest waiting orders, whole, up to `max_orders` (or
/// about `MAX_TASKS` bin visits), each with its own tote. A picker with a list in progress gets
/// that one back, so a crashed handheld just picks up where it left off.
///
/// - 201 with the new list, 200 with the resumed one, 204 if nothing is waiting.
async fn claim(State(outbox): State<Outbox>, Json(request): Json<ClaimRequest>) -> Response {
    let picker_id = request.picker_id.trim().to_string();
    if picker_id.is_empty() || picker_id.len() > 64 {
        return error(
            StatusCode::BAD_REQUEST,
            "picker_id must be 1 to 64 characters",
        );
    }
    let max_orders = request
        .max_orders
        .unwrap_or(DEFAULT_ORDERS)
        .clamp(1, MAX_ORDERS);

    let mut attempt = 0;
    let outcome = loop {
        attempt += 1;
        match try_claim(&outbox, &picker_id, max_orders).await {
            Err(e) if e.is_transient() && attempt < ATTEMPTS => backoff(attempt).await,
            other => break other,
        }
    };
    let (status, list) = match outcome {
        Ok(Claimed::NothingToPick) => return StatusCode::NO_CONTENT.into_response(),
        Ok(Claimed::Resumed(list)) => (StatusCode::OK, list),
        Ok(Claimed::New(list)) => (StatusCode::CREATED, list),
        Err(e) => return ApiError::from(e).into_response(),
    };
    match with_tasks(&outbox, list).await {
        Ok(row) => (status, Json(row)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn try_claim(
    outbox: &Outbox,
    picker_id: &str,
    max_orders: u32,
) -> Result<Claimed, OutboxError> {
    let mut uow = outbox.begin().await?;
    if let Some(active) = lists(outbox)
        .find_one(doc! { "picker_id": picker_id, "status": "active" })
        .session(uow.session())
        .await?
    {
        uow.abort().await;
        return Ok(Claimed::Resumed(active));
    }

    let waiting: Vec<PickOrder> = orders(outbox)
        .find(doc! { "status": "waiting" })
        .sort(doc! { "allocated_at": 1, "_id": 1 })
        .limit(i64::from(max_orders))
        .session(uow.session())
        .await?
        .stream(uow.session())
        .try_collect()
        .await?;
    // Whole orders only (everything each has left to pick), so each tote leaves the cart
    // complete. A waiting order has nothing on another list, so what's left is pending.
    let mut chosen = Vec::new();
    let mut task_count = 0;
    for order in waiting {
        let left = order.tasks.saturating_sub(order.tasks_picked);
        if !chosen.is_empty() && task_count + left > MAX_TASKS {
            break;
        }
        task_count += left;
        chosen.push(order);
    }
    if chosen.is_empty() {
        uow.abort().await;
        return Ok(Claimed::NothingToPick);
    }

    let pick_list_id = short_id("PL");
    let now = Utc::now();
    let now_bson = DateTime::from_millis(now.timestamp_millis());
    let mut list_orders = Vec::with_capacity(chosen.len());
    task_count = 0;
    for order in &chosen {
        let tote_id = short_id("TOTE");
        let pending: Vec<PickTask> = tasks(outbox)
            .find(doc! { "order_id": &order.order_id, "status": "pending" })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        let order_tasks = pending.len() as u32;
        let order_units: u32 = pending.iter().map(|t| t.quantity).sum();
        task_count += order_tasks;
        // Filtering on "waiting" means a concurrent claim of the same order conflicts and
        // one of the two transactions is retried.
        orders(outbox)
            .update_one(
                doc! { "_id": &order.order_id, "status": "waiting" },
                doc! {
                    "$set": {
                        "status": "picking",
                        "pick_list_id": &pick_list_id,
                        "tote_id": &tote_id,
                        "picker_id": picker_id,
                    },
                    "$push": { "totes": &tote_id },
                },
            )
            .session(uow.session())
            .await?;
        tasks(outbox)
            .update_many(
                doc! { "order_id": &order.order_id, "status": "pending" },
                doc! { "$set": {
                    "status": "assigned",
                    "pick_list_id": &pick_list_id,
                    "tote_id": &tote_id,
                    "picker_id": picker_id,
                } },
            )
            .session(uow.session())
            .await?;

        let mut event = EventEnvelope::new(OrderPickingStarted {
            order_id: order.order_id.clone(),
            pick_list_id: pick_list_id.clone(),
            picker_id: picker_id.to_string(),
            tote_id: tote_id.clone(),
            started_at: now,
        });
        event.correlation_id = order.correlation_id.clone();
        event.causation_id = Some(order.allocated_event_id.clone());
        uow.publish(&event).await?;

        list_orders.push(ListOrder {
            order_id: order.order_id.clone(),
            tote_id,
            tasks: order_tasks,
            tasks_picked: 0,
            units: order_units,
            units_short: 0,
        });
    }

    let list = PickList {
        pick_list_id,
        picker_id: picker_id.to_string(),
        status: ListStatus::Active,
        tasks_total: task_count,
        tasks_picked: 0,
        tasks_short: 0,
        units_total: list_orders.iter().map(|o| o.units).sum(),
        units_picked: 0,
        units_short: 0,
        orders: list_orders,
        created_at: now_bson,
        completed_at: None,
        last_activity_at: now_bson,
    };
    lists(outbox)
        .insert_one(&list)
        .session(uow.session())
        .await?;
    uow.commit().await?;

    tracing::info!(
        pick_list_id = list.pick_list_id,
        picker_id,
        orders = list.orders.len(),
        tasks = list.tasks_total,
        "Pick list created"
    );
    Ok(Claimed::New(list))
}

// ── Confirming a pick ───────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct PickRequest {
    task_id: String,
    /// Units found and put in the tote. Fewer than the task asks for is a short pick.
    quantity: u32,
}

#[derive(Serialize)]
struct PickResult {
    task: TaskRow,
    short: bool,
    order_complete: bool,
    list_complete: bool,
}

enum Picked {
    Done(PickResult),
    NotFound,
    AlreadyDone,
    TooMany(u32),
}

/// Confirm a pick. The task is closed and the units picked published as `ItemPicked`
/// (inventory and stow take them out of the bin). All in one transaction.
///
/// Fewer units than asked for is a short pick: the task closes as `short`, `PickShorted` is
/// published (inventory reserves the missing units elsewhere and ICQA counts the bin), and the
/// order isn't complete until the replacement has been picked too.
///
/// - 200 with the result; 404 unknown task or list; 409 already picked; 422 too many units.
async fn pick(
    State(outbox): State<Outbox>,
    Path(pick_list_id): Path<String>,
    Json(request): Json<PickRequest>,
) -> Response {
    let mut attempt = 0;
    let outcome = loop {
        attempt += 1;
        match try_pick(&outbox, &pick_list_id, &request).await {
            Err(e) if e.is_transient() && attempt < ATTEMPTS => backoff(attempt).await,
            other => break other,
        }
    };
    match outcome {
        Ok(Picked::Done(result)) => Json(result).into_response(),
        Ok(Picked::NotFound) => error(
            StatusCode::NOT_FOUND,
            format!("no task {} on pick list {pick_list_id}", request.task_id),
        ),
        Ok(Picked::AlreadyDone) => error(StatusCode::CONFLICT, "already picked"),
        Ok(Picked::TooMany(expected)) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("this pick is for {expected} unit(s); put the extra back"),
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// Where an order stands once one of its tasks closes.
fn order_status_after(order: &PickOrder, list_part_done: bool) -> OrderStatus {
    if order.tasks_picked >= order.tasks && order.pending_replacements == 0 {
        OrderStatus::Picked
    } else if !list_part_done {
        OrderStatus::Picking
    } else if order.tasks_picked < order.tasks {
        // Replacement tasks arrived while it was on this list.
        OrderStatus::Waiting
    } else {
        OrderStatus::Short
    }
}

async fn try_pick(
    outbox: &Outbox,
    pick_list_id: &str,
    request: &PickRequest,
) -> Result<Picked, OutboxError> {
    let mut uow = outbox.begin().await?;
    let Some(task) = tasks(outbox)
        .find_one(doc! { "_id": &request.task_id, "pick_list_id": pick_list_id })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Picked::NotFound);
    };
    if task.status != TaskStatus::Assigned {
        uow.abort().await;
        return Ok(Picked::AlreadyDone);
    }
    if request.quantity > task.quantity {
        uow.abort().await;
        return Ok(Picked::TooMany(task.quantity));
    }
    let found = request.quantity;
    let missing = task.quantity - found;
    let short = missing > 0;

    let now = Utc::now();
    let now_bson = DateTime::from_millis(now.timestamp_millis());
    let status = if short {
        TaskStatus::Short
    } else {
        TaskStatus::Picked
    };
    let mut set = doc! { "status": to_bson(&status).map_err(mongodb::error::Error::from)?, "picked_at": now_bson };
    if short {
        set.insert("found", i64::from(found));
    }
    tasks(outbox)
        .update_one(
            doc! { "_id": &task.task_id, "status": "assigned" },
            doc! { "$set": set },
        )
        .session(uow.session())
        .await?;

    let order = orders(outbox)
        .find_one_and_update(
            doc! { "_id": &task.order_id },
            doc! { "$inc": {
                "tasks_picked": 1,
                "units_picked": i64::from(found),
                "units_short": i64::from(missing),
                "pending_replacements": i64::from(short),
            } },
        )
        .return_document(ReturnDocument::After)
        .session(uow.session())
        .await?
        .ok_or_else(|| mongodb::error::Error::custom(format!("order {} missing", task.order_id)))?;
    let list = lists(outbox)
        .find_one_and_update(
            doc! { "_id": pick_list_id, "orders.order_id": &task.order_id },
            doc! {
                "$inc": {
                    "tasks_picked": 1,
                    "tasks_short": i64::from(short),
                    "units_picked": i64::from(found),
                    "units_short": i64::from(missing),
                    "orders.$.tasks_picked": 1,
                    "orders.$.units_short": i64::from(missing),
                },
                "$set": { "last_activity_at": now_bson },
            },
        )
        .return_document(ReturnDocument::After)
        .session(uow.session())
        .await?
        .ok_or_else(|| {
            mongodb::error::Error::custom(format!("pick list {pick_list_id} missing"))
        })?;

    let picker_id = task.picker_id.clone().unwrap_or_default();
    let tote_id = task.tote_id.clone().unwrap_or_default();
    // Each event in the order's flow, caused by the allocation it carries out.
    let cause = order.allocated_event_id.clone();
    let mut last_event = cause.clone();
    if found > 0 {
        let mut picked = EventEnvelope::new(ItemPicked {
            pick_id: task.task_id.clone(),
            pick_list_id: pick_list_id.to_string(),
            order_id: task.order_id.clone(),
            sku: task.sku,
            bin_id: task.bin_id.clone(),
            quantity: found,
            tote_id: tote_id.clone(),
            picker_id: picker_id.clone(),
            picked_at: now,
        });
        picked.correlation_id = order.correlation_id.clone();
        picked.causation_id = Some(cause.clone());
        uow.publish(&picked).await?;
        last_event = picked.event_id;
    }
    if short {
        let mut shorted = EventEnvelope::new(PickShorted {
            short_id: short_id("SH"),
            pick_id: task.task_id.clone(),
            pick_list_id: pick_list_id.to_string(),
            order_id: task.order_id.clone(),
            sku: task.sku,
            bin_id: task.bin_id.clone(),
            expected: task.quantity,
            found,
            tote_id: tote_id.clone(),
            picker_id: picker_id.clone(),
            reported_at: now,
        });
        shorted.correlation_id = order.correlation_id.clone();
        shorted.causation_id = Some(cause.clone());
        uow.publish(&shorted).await?;
    }

    let list_part_done = list
        .orders
        .iter()
        .find(|o| o.order_id == task.order_id)
        .is_some_and(|o| o.tasks_picked >= o.tasks);
    let order_status = order_status_after(&order, list_part_done);
    let order_complete = order_status == OrderStatus::Picked;
    if order_status != OrderStatus::Picking {
        let mut set =
            doc! { "status": to_bson(&order_status).map_err(mongodb::error::Error::from)? };
        if order_complete {
            set.insert("picked_at", now_bson);
        }
        orders(outbox)
            .update_one(doc! { "_id": &order.order_id }, doc! { "$set": set })
            .session(uow.session())
            .await?;
    }
    if order_complete {
        let items = tote_contents(outbox, &mut uow, &order.order_id).await?;
        let mut done = EventEnvelope::new(OrderPicked {
            order_id: order.order_id.clone(),
            pick_list_id: pick_list_id.to_string(),
            picker_id: picker_id.clone(),
            tote_id: tote_id.clone(),
            units: order.units_picked,
            picked_at: now,
            totes: order.totes.clone(),
            items,
        });
        done.correlation_id = order.correlation_id.clone();
        done.causation_id = Some(last_event);
        uow.publish(&done).await?;
    }
    let list_complete = list.tasks_picked >= list.tasks_total;
    if list_complete {
        lists(outbox)
            .update_one(
                doc! { "_id": pick_list_id },
                doc! { "$set": { "status": "completed", "completed_at": now_bson } },
            )
            .session(uow.session())
            .await?;
    }
    uow.commit().await?;

    tracing::info!(
        pick_list_id,
        order_id = task.order_id,
        bin_id = task.bin_id,
        sku = %task.sku,
        expected = task.quantity,
        found,
        order = ?order_status,
        list_complete,
        "{}",
        if short { "Short pick" } else { "Picked" }
    );
    Ok(Picked::Done(PickResult {
        task: TaskRow::from(PickTask {
            status,
            picked_at: Some(now_bson),
            found: short.then_some(found),
            ..task
        }),
        short,
        order_complete,
        list_complete,
    }))
}

/// What's in each of an order's totes: units picked per SKU and tote (short picks count what
/// was found). Read inside the transaction, so it includes the pick being confirmed.
async fn tote_contents(
    outbox: &Outbox,
    uow: &mut common_outbox::UnitOfWork,
    order_id: &str,
) -> Result<Vec<ToteItem>, OutboxError> {
    let done: Vec<PickTask> = tasks(outbox)
        .find(doc! { "order_id": order_id, "status": { "$in": ["picked", "short"] } })
        .session(uow.session())
        .await?
        .stream(uow.session())
        .try_collect()
        .await?;
    let mut contents: std::collections::BTreeMap<(String, Sku), u32> = Default::default();
    for task in done {
        let units = match task.status {
            TaskStatus::Short => task.found.unwrap_or(0),
            _ => task.quantity,
        };
        if units > 0 {
            *contents
                .entry((task.tote_id.unwrap_or_default(), task.sku))
                .or_default() += units;
        }
    }
    Ok(contents
        .into_iter()
        .map(|((tote_id, sku), quantity)| ToteItem {
            sku,
            quantity,
            tote_id,
        })
        .collect())
}

/// Statuses as the order service sees them; here so the wire names are pinned by a test.
#[allow(dead_code)]
const ORDER_STATUSES: [OrderStatus; 4] = [
    OrderStatus::Waiting,
    OrderStatus::Picking,
    OrderStatus::Short,
    OrderStatus::Picked,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_have_a_prefix_and_eight_characters() {
        let id = short_id("TOTE");
        assert!(id.starts_with("TOTE-"));
        assert_eq!(id.len(), "TOTE-".len() + 8);
    }

    #[test]
    fn wire_names() {
        let names: Vec<String> = ORDER_STATUSES
            .iter()
            .map(|s| {
                serde_json::to_value(s)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(names, ["waiting", "picking", "short", "picked"]);
        assert_eq!(serde_json::to_value(ListStatus::Active).unwrap(), "active");
        assert_eq!(
            serde_json::to_value(TaskStatus::Assigned).unwrap(),
            "assigned"
        );
        assert_eq!(serde_json::to_value(TaskStatus::Short).unwrap(), "short");
    }

    fn order(tasks: u32, closed: u32, pending_replacements: u32) -> PickOrder {
        PickOrder {
            order_id: "O-1".into(),
            status: OrderStatus::Picking,
            tasks,
            tasks_picked: closed,
            units: tasks,
            units_picked: 0,
            units_short: 0,
            pending_replacements,
            awaiting_stock: false,
            totes: Vec::new(),
            allocated_at: DateTime::now(),
            correlation_id: String::new(),
            allocated_event_id: String::new(),
            pick_list_id: None,
            tote_id: None,
            picker_id: None,
            picked_at: None,
        }
    }

    #[test]
    fn order_status_after_a_task_closes() {
        // Everything picked, nothing short.
        assert_eq!(
            order_status_after(&order(3, 3, 0), true),
            OrderStatus::Picked
        );
        // More of it on this list.
        assert_eq!(
            order_status_after(&order(3, 2, 0), false),
            OrderStatus::Picking
        );
        // This list's part is done but a short hasn't been reserved again.
        assert_eq!(
            order_status_after(&order(3, 3, 1), true),
            OrderStatus::Short
        );
        // A replacement arrived while it was on the list: back in the queue.
        assert_eq!(
            order_status_after(&order(4, 3, 0), true),
            OrderStatus::Waiting
        );
    }
}
