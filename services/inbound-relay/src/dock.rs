//! The receiving dock: trucks, the cases they carry, and receiving those cases into totes.
//!
//! ## The flow
//!
//! 1. **A truck arrives** with a manifest of cases (`POST /api/trucks`). It backs onto a free
//!    inbound door, or waits in the yard until one frees up.
//! 2. **Unloaders** pull cases off it one at a time (`POST /api/trucks/{id}/unload`); each lands
//!    on the dock floor, waiting to be received. When the last case is off, the truck leaves
//!    and the next truck in the yard takes its door.
//! 3. **Receivers** take the oldest case off the dock (`POST /api/cases/claim`), open it, scan
//!    its units into a tote and set aside any that are damaged (`POST /api/cases/{id}/receive`).
//!    That writes the receipt and publishes `ItemsReceived` (with the tote) and, for damaged
//!    units, `ProblemReported`, all in one transaction. The tote goes on to stow.

use common_events::Sku;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use common_events::inbound::ItemsReceived;
use common_events::problem_solve::{ProblemReason, ProblemReported, ProblemSource};
use common_events::EventEnvelope;
use common_outbox::{is_duplicate_key, Outbox, OutboxError};
use common_runtime::api::{iso, seconds_ago, ApiError, ApiResult};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime, Document};
use mongodb::options::ReturnDocument;
use mongodb::{Collection, IndexModel};
use serde::{Deserialize, Serialize};
use serde_json::json;

const ATTEMPTS: u32 = 5;
/// Biggest manifest a truck may bring.
const MAX_CASES: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruckStatus {
    /// Waiting for a door.
    Yard,
    /// At a door, being unloaded.
    Unloading,
    /// Empty and gone.
    Departed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Truck {
    #[serde(rename = "_id")]
    pub truck_id: String,
    pub shipment_id: u64,
    pub status: TruckStatus,
    pub door: Option<String>,
    pub cases: u32,
    pub units: u32,
    pub cases_unloaded: u32,
    pub arrived_at: DateTime,
    pub docked_at: Option<DateTime>,
    pub departed_at: Option<DateTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseStatus {
    OnTruck,
    /// Unloaded, waiting for a receiver.
    OnDock,
    /// A receiver has it open.
    Receiving,
    Received,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Case {
    #[serde(rename = "_id")]
    pub case_id: String,
    pub truck_id: String,
    pub shipment_id: u64,
    /// Position in the trailer: cases come off in this order.
    pub seq: u32,
    pub sku: Sku,
    pub quantity: u32,
    pub status: CaseStatus,
    pub unloaded_by: Option<String>,
    pub unloaded_at: Option<DateTime>,
    pub receiver_id: Option<u64>,
    pub claimed_at: Option<DateTime>,
    pub received_at: Option<DateTime>,
    pub tote_id: Option<String>,
    pub receipt_id: Option<String>,
    #[serde(default)]
    pub damaged: u32,
}

/// The inbound service's record of a receive. This is the business state that the
/// `ItemsReceived` event describes; both are written in the same transaction.
#[derive(Debug, Serialize, Deserialize)]
pub struct Receipt {
    #[serde(rename = "_id")]
    pub receipt_id: String,
    pub shipment_id: u64,
    pub sku: Sku,
    /// Every unit scanned, including any damaged.
    pub quantity: u32,
    /// Units found damaged and sent to Problem Solve.
    #[serde(default)]
    pub damaged: u32,
    pub received_by: u64,
    pub received_at: DateTime,
    pub case_id: Option<String>,
    pub tote_id: Option<String>,
}

#[derive(Clone)]
pub struct Dock {
    outbox: Outbox,
    doors: Arc<Vec<String>>,
}

impl Dock {
    pub fn new(outbox: Outbox, doors: u32) -> Self {
        Self {
            outbox,
            doors: Arc::new((1..=doors.max(1)).map(|n| format!("IN-{n:02}")).collect()),
        }
    }

    fn trucks(&self) -> Collection<Truck> {
        self.outbox.database().collection("trucks")
    }

    fn cases(&self) -> Collection<Case> {
        self.outbox.database().collection("cases")
    }

    fn receipts(&self) -> Collection<Receipt> {
        self.outbox.database().collection("receipts")
    }
}

pub fn truck_indexes() -> Vec<IndexModel> {
    use mongodb::options::IndexOptions;
    vec![
        // One truck per door at a time.
        IndexModel::builder()
            .keys(doc! { "door": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! { "status": "unloading" })
                    .name("one_truck_per_door".to_string())
                    .build(),
            )
            .build(),
        IndexModel::builder()
            .keys(doc! { "status": 1, "arrived_at": 1 })
            .build(),
    ]
}

pub fn case_indexes() -> Vec<IndexModel> {
    vec![
        IndexModel::builder()
            .keys(doc! { "truck_id": 1, "status": 1, "seq": 1 })
            .build(),
        IndexModel::builder()
            .keys(doc! { "status": 1, "unloaded_at": 1 })
            .build(),
        IndexModel::builder()
            .keys(doc! { "receiver_id": 1, "status": 1 })
            .build(),
    ]
}

pub fn routes(dock: Dock) -> Router {
    Router::new()
        .route("/api/trucks", get(list_trucks).post(arrive))
        .route("/api/trucks/{truck_id}", get(one_truck))
        .route("/api/trucks/{truck_id}/unload", post(unload))
        .route("/api/dock/doors", get(doors))
        .route("/api/dock/summary", get(summary))
        .route("/api/cases", get(list_cases))
        .route("/api/cases/in-flight", get(in_flight))
        .route("/api/cases/claim", post(claim))
        .route("/api/cases/{case_id}", get(one_case))
        .route("/api/cases/{case_id}/receive", post(receive))
        .with_state(dock)
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn short_id(prefix: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("{prefix}-{}", &id[..8])
}

fn valid_id(field: &str, value: &str) -> Result<String, Response> {
    let value = value.trim();
    if value.is_empty() || value.len() > 64 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            format!("{field} must be 1 to 64 characters"),
        ));
    }
    Ok(value.to_string())
}

/// Retry a transaction on transient errors (write conflicts between concurrent workers).
async fn with_retries<T, F, Fut>(mut attempt_once: F) -> Result<T, OutboxError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, OutboxError>>,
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
struct TruckRow {
    truck_id: String,
    shipment_id: u64,
    status: TruckStatus,
    door: Option<String>,
    cases: u32,
    units: u32,
    cases_unloaded: u32,
    cases_received: u32,
    arrived_at: String,
    docked_at: Option<String>,
    departed_at: Option<String>,
}

#[derive(Serialize)]
struct CaseRow {
    case_id: String,
    truck_id: String,
    shipment_id: u64,
    sku: Sku,
    quantity: u32,
    status: CaseStatus,
    unloaded_by: Option<String>,
    unloaded_at: Option<String>,
    receiver_id: Option<u64>,
    claimed_at: Option<String>,
    received_at: Option<String>,
    tote_id: Option<String>,
    receipt_id: Option<String>,
    damaged: u32,
}

impl From<Case> for CaseRow {
    fn from(c: Case) -> Self {
        Self {
            case_id: c.case_id,
            truck_id: c.truck_id,
            shipment_id: c.shipment_id,
            sku: c.sku,
            quantity: c.quantity,
            status: c.status,
            unloaded_by: c.unloaded_by,
            unloaded_at: c.unloaded_at.map(iso),
            receiver_id: c.receiver_id,
            claimed_at: c.claimed_at.map(iso),
            received_at: c.received_at.map(iso),
            tote_id: c.tote_id,
            receipt_id: c.receipt_id,
            damaged: c.damaged,
        }
    }
}

/// Trucks as rows, with how many of each one's cases have been received.
async fn truck_rows(dock: &Dock, trucks: Vec<Truck>) -> Result<Vec<TruckRow>, ApiError> {
    let ids: Vec<&str> = trucks.iter().map(|t| t.truck_id.as_str()).collect();
    let mut received = std::collections::HashMap::new();
    let mut cursor = dock
        .cases()
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": { "truck_id": { "$in": ids }, "status": "received" } },
            doc! { "$group": { "_id": "$truck_id", "n": { "$sum": 1 } } },
        ])
        .await?;
    while let Some(d) = cursor.try_next().await? {
        if let Ok(id) = d.get_str("_id") {
            received.insert(id.to_string(), d.get_i32("n").unwrap_or(0) as u32);
        }
    }
    Ok(trucks
        .into_iter()
        .map(|t| TruckRow {
            cases_received: received.get(&t.truck_id).copied().unwrap_or(0),
            truck_id: t.truck_id,
            shipment_id: t.shipment_id,
            status: t.status,
            door: t.door,
            cases: t.cases,
            units: t.units,
            cases_unloaded: t.cases_unloaded,
            arrived_at: iso(t.arrived_at),
            docked_at: t.docked_at.map(iso),
            departed_at: t.departed_at.map(iso),
        })
        .collect())
}

async fn truck_row(dock: &Dock, truck: Truck) -> Result<TruckRow, ApiError> {
    Ok(truck_rows(dock, vec![truck]).await?.remove(0))
}

// ── Trucks ──────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ManifestCase {
    sku: Sku,
    quantity: u32,
}

#[derive(Deserialize)]
struct Arrival {
    /// Optional, so a retried request doesn't bring the same truck twice.
    truck_id: Option<String>,
    shipment_id: u64,
    cases: Vec<ManifestCase>,
}

/// A truck arrives with its manifest. It takes a free door, or waits in the yard.
///
/// - 201 with the truck; 200 if `truck_id` already arrived; 400 bad manifest.
async fn arrive(State(dock): State<Dock>, Json(arrival): Json<Arrival>) -> Response {
    if arrival.cases.is_empty() || arrival.cases.len() > MAX_CASES {
        return error(
            StatusCode::BAD_REQUEST,
            format!("a truck brings 1 to {MAX_CASES} cases"),
        );
    }
    if arrival.cases.iter().any(|c| c.quantity == 0) {
        return error(
            StatusCode::BAD_REQUEST,
            "every case holds at least one unit",
        );
    }
    let truck_id = match arrival.truck_id.as_deref() {
        Some(id) => match valid_id("truck_id", id) {
            Ok(id) => id,
            Err(r) => return r,
        },
        None => short_id("TRK"),
    };
    let result = async {
        if let Some(existing) = dock.trucks().find_one(doc! { "_id": &truck_id }).await? {
            return Ok::<_, ApiError>((StatusCode::OK, existing));
        }
        let now = DateTime::now();
        let cases: Vec<Case> = arrival
            .cases
            .iter()
            .enumerate()
            .map(|(i, c)| Case {
                case_id: short_id("CASE"),
                truck_id: truck_id.clone(),
                shipment_id: arrival.shipment_id,
                seq: i as u32,
                sku: c.sku,
                quantity: c.quantity,
                status: CaseStatus::OnTruck,
                unloaded_by: None,
                unloaded_at: None,
                receiver_id: None,
                claimed_at: None,
                received_at: None,
                tote_id: None,
                receipt_id: None,
                damaged: 0,
            })
            .collect();
        let truck = Truck {
            truck_id: truck_id.clone(),
            shipment_id: arrival.shipment_id,
            status: TruckStatus::Yard,
            door: None,
            cases: cases.len() as u32,
            units: arrival.cases.iter().map(|c| c.quantity).sum(),
            cases_unloaded: 0,
            arrived_at: now,
            docked_at: None,
            departed_at: None,
        };
        let mut attempt = 0;
        let truck = loop {
            attempt += 1;
            match place_truck(&dock, truck.clone(), &cases).await {
                Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                    tokio::time::sleep(std::time::Duration::from_millis(20 * u64::from(attempt)))
                        .await
                }
                Ok(Placed::AlreadyHere(existing)) => return Ok((StatusCode::OK, *existing)),
                Ok(Placed::New(truck)) => break *truck,
                Err(e) => return Err(e.into()),
            }
        };
        tracing::info!(
            truck_id,
            shipment_id = truck.shipment_id,
            cases = truck.cases,
            door = truck.door,
            "Truck arrived"
        );
        Ok((StatusCode::CREATED, truck))
    }
    .await;
    match result {
        Ok((status, truck)) => match truck_row(&dock, truck).await {
            Ok(row) => (status, Json(row)).into_response(),
            Err(e) => e.into_response(),
        },
        Err(e) => e.into_response(),
    }
}

enum Placed {
    New(Box<Truck>),
    AlreadyHere(Box<Truck>),
}

/// Put an arriving truck at a free door if there is one, else in the yard. The truck and its
/// cases are written in one transaction, and the truck id is unique: of two tries at the same
/// arrival, one gets in and the other finds it there, so the cases are never added twice.
async fn place_truck(dock: &Dock, mut truck: Truck, cases: &[Case]) -> Result<Placed, OutboxError> {
    let mut spots: Vec<Option<String>> = free_doors(dock).await?.into_iter().map(Some).collect();
    spots.push(None);
    let now = truck.arrived_at;
    for door in spots {
        truck.status = if door.is_some() {
            TruckStatus::Unloading
        } else {
            TruckStatus::Yard
        };
        truck.docked_at = door.as_ref().map(|_| now);
        truck.door = door;
        let mut uow = dock.outbox.begin().await?;
        match dock
            .trucks()
            .insert_one(&truck)
            .session(uow.session())
            .await
        {
            Ok(_) => {}
            Err(e) if is_duplicate_key(&e) => {
                uow.abort().await;
                if let Some(existing) = dock
                    .trucks()
                    .find_one(doc! { "_id": &truck.truck_id })
                    .await?
                {
                    return Ok(Placed::AlreadyHere(Box::new(existing)));
                }
                // Someone else took the door first; try the next.
                continue;
            }
            Err(e) => {
                uow.abort().await;
                return Err(e.into());
            }
        }
        dock.cases()
            .insert_many(cases)
            .session(uow.session())
            .await?;
        uow.commit().await?;
        return Ok(Placed::New(Box::new(truck)));
    }
    // The yard always has room, so only a truck id that keeps clashing gets here.
    Err(mongodb::error::Error::custom(format!("couldn't place truck {}", truck.truck_id)).into())
}

/// Doors with no truck at them, in door order.
async fn free_doors(dock: &Dock) -> mongodb::error::Result<Vec<String>> {
    let taken = dock
        .trucks()
        .distinct("door", doc! { "status": "unloading" })
        .await?;
    Ok(dock
        .doors
        .iter()
        .filter(|d| !taken.iter().any(|t| t.as_str() == Some(d.as_str())))
        .cloned()
        .collect())
}

/// Bring trucks waiting in the yard onto free doors, oldest first.
async fn dock_from_yard(dock: &Dock) -> mongodb::error::Result<()> {
    for door in free_doors(dock).await? {
        let moved = dock
            .trucks()
            .find_one_and_update(
                doc! { "status": "yard" },
                doc! { "$set": { "status": "unloading", "door": &door, "docked_at": DateTime::now() } },
            )
            .sort(doc! { "arrived_at": 1 })
            .return_document(ReturnDocument::After)
            .await;
        match moved {
            Ok(Some(truck)) => {
                tracing::info!(
                    truck_id = truck.truck_id,
                    door,
                    "Truck moved from the yard to a door"
                )
            }
            Ok(None) => break,
            // Another request docked a truck there first.
            Err(e) if is_duplicate_key(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct TruckParams {
    status: Option<TruckStatus>,
    limit: Option<i64>,
}

/// Yard and unloading trucks oldest first; departed most recent first.
async fn list_trucks(
    State(dock): State<Dock>,
    Query(params): Query<TruckParams>,
) -> ApiResult<Vec<TruckRow>> {
    let status = params.status.unwrap_or(TruckStatus::Unloading);
    let sort = match status {
        TruckStatus::Departed => doc! { "departed_at": -1 },
        _ => doc! { "arrived_at": 1 },
    };
    let trucks: Vec<Truck> = dock
        .trucks()
        .find(doc! { "status": to_bson(&status)? })
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(truck_rows(&dock, trucks).await?))
}

async fn one_truck(State(dock): State<Dock>, Path(truck_id): Path<String>) -> Response {
    match dock.trucks().find_one(doc! { "_id": &truck_id }).await {
        Ok(Some(truck)) => match truck_row(&dock, truck).await {
            Ok(row) => Json(row).into_response(),
            Err(e) => e.into_response(),
        },
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no truck {truck_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Serialize)]
struct DoorRow {
    door: String,
    truck: Option<TruckRow>,
}

async fn doors(State(dock): State<Dock>) -> ApiResult<Vec<DoorRow>> {
    let at_doors: Vec<Truck> = dock
        .trucks()
        .find(doc! { "status": "unloading" })
        .await?
        .try_collect()
        .await?;
    let mut rows = truck_rows(&dock, at_doors).await?;
    Ok(Json(
        dock.doors
            .iter()
            .map(|door| DoorRow {
                door: door.clone(),
                truck: rows
                    .iter()
                    .position(|t| t.door.as_deref() == Some(door))
                    .map(|i| rows.swap_remove(i)),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
struct AssociateRequest {
    associate_id: String,
}

enum Unloaded {
    Case(Box<Case>),
    /// The truck was already empty.
    Empty,
    NotFound,
    /// In the yard, or already gone.
    NotAtDoor(TruckStatus),
}

/// Take the next case off a truck and put it on the dock. Taking the last one sends the truck
/// away and brings the next one in from the yard.
///
/// - 200 with the case; 204 the truck is empty; 404 unknown truck; 409 not at a door.
async fn unload(
    State(dock): State<Dock>,
    Path(truck_id): Path<String>,
    Json(request): Json<AssociateRequest>,
) -> Response {
    let associate_id = match valid_id("associate_id", &request.associate_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let outcome = with_retries(|| try_unload(&dock, &truck_id, &associate_id)).await;
    if let Err(e) = dock_from_yard(&dock).await {
        tracing::warn!("Couldn't dock trucks from the yard: {e}");
    }
    match outcome {
        Ok(Unloaded::Case(case)) => Json(CaseRow::from(*case)).into_response(),
        Ok(Unloaded::Empty) => StatusCode::NO_CONTENT.into_response(),
        Ok(Unloaded::NotFound) => error(StatusCode::NOT_FOUND, format!("no truck {truck_id}")),
        Ok(Unloaded::NotAtDoor(status)) => error(
            StatusCode::CONFLICT,
            match status {
                TruckStatus::Yard => "the truck is waiting in the yard for a door",
                _ => "the truck has already left",
            },
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

async fn try_unload(
    dock: &Dock,
    truck_id: &str,
    associate_id: &str,
) -> Result<Unloaded, OutboxError> {
    let mut uow = dock.outbox.begin().await?;
    let Some(truck) = dock
        .trucks()
        .find_one(doc! { "_id": truck_id })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Unloaded::NotFound);
    };
    if truck.status != TruckStatus::Unloading {
        uow.abort().await;
        return Ok(Unloaded::NotAtDoor(truck.status));
    }
    let now = DateTime::now();
    let case = dock
        .cases()
        .find_one_and_update(
            doc! { "truck_id": truck_id, "status": "on_truck" },
            doc! { "$set": { "status": "on_dock", "unloaded_by": associate_id, "unloaded_at": now } },
        )
        .sort(doc! { "seq": 1 })
        .return_document(ReturnDocument::After)
        .session(uow.session())
        .await?;
    let unloaded = truck.cases_unloaded + u32::from(case.is_some());
    let mut set = doc! { "cases_unloaded": unloaded as i64 };
    if unloaded >= truck.cases {
        set.insert("status", "departed");
        set.insert("departed_at", now);
    }
    dock.trucks()
        .update_one(doc! { "_id": truck_id }, doc! { "$set": set })
        .session(uow.session())
        .await?;
    uow.commit().await?;
    if unloaded >= truck.cases {
        tracing::info!(truck_id, door = truck.door, "Truck empty, departed");
    }
    Ok(match case {
        Some(case) => Unloaded::Case(Box::new(case)),
        None => Unloaded::Empty,
    })
}

// ── Cases ───────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct CaseParams {
    status: Option<CaseStatus>,
    truck_id: Option<String>,
    limit: Option<i64>,
}

/// On the dock and being received: oldest first. Received: most recent first.
async fn list_cases(
    State(dock): State<Dock>,
    Query(params): Query<CaseParams>,
) -> ApiResult<Vec<CaseRow>> {
    let status = params.status.unwrap_or(CaseStatus::OnDock);
    let mut filter = doc! { "status": to_bson(&status)? };
    if let Some(truck_id) = &params.truck_id {
        filter.insert("truck_id", truck_id);
    }
    let sort = match status {
        CaseStatus::OnTruck => doc! { "seq": 1 },
        CaseStatus::Received => doc! { "received_at": -1 },
        _ => doc! { "unloaded_at": 1 },
    };
    let cases: Vec<Case> = dock
        .cases()
        .find(filter)
        .sort(sort)
        .limit(params.limit.unwrap_or(50).clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok(Json(cases.into_iter().map(CaseRow::from).collect()))
}

async fn one_case(State(dock): State<Dock>, Path(case_id): Path<String>) -> Response {
    match dock.cases().find_one(doc! { "_id": &case_id }).await {
        Ok(Some(case)) => Json(CaseRow::from(case)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("no case {case_id}")),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
struct ReceiverRequest {
    receiver_id: u64,
}

/// A case claimed this long ago and still not received is offered to the next receiver:
/// whoever had it has gone (it's longer than any break).
const CLAIM_TIMEOUT_MS: i64 = 45 * 60 * 1000;

/// Give a receiver the case that's been waiting on the dock longest, or the one they have. A
/// case someone claimed over 45 minutes ago and hasn't received is up for grabs again.
///
/// - 201 new, 200 resumed, 204 nothing on the dock.
async fn claim(State(dock): State<Dock>, Json(request): Json<ReceiverRequest>) -> Response {
    let receiver = request.receiver_id as i64;
    let result = async {
        if let Some(mine) = dock
            .cases()
            .find_one(doc! { "receiver_id": receiver, "status": "receiving" })
            .await?
        {
            return Ok::<_, mongodb::error::Error>(Some((StatusCode::OK, mine)));
        }
        let stale = DateTime::from_millis(DateTime::now().timestamp_millis() - CLAIM_TIMEOUT_MS);
        let claimed = dock
            .cases()
            .find_one_and_update(
                doc! { "$or": [
                    { "status": "on_dock" },
                    // Claimed, but left: the receiver went home mid-case.
                    { "status": "receiving", "claimed_at": { "$lt": stale } },
                ] },
                doc! { "$set": {
                    "status": "receiving",
                    "receiver_id": receiver,
                    "claimed_at": DateTime::now(),
                } },
            )
            .sort(doc! { "unloaded_at": 1 })
            .return_document(ReturnDocument::After)
            .await?;
        Ok(claimed.map(|c| (StatusCode::CREATED, c)))
    }
    .await;
    match result {
        Ok(Some((status, case))) => (status, Json(CaseRow::from(case))).into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
struct ReceiveRequest {
    receiver_id: u64,
    /// The tote the good units went into.
    tote_id: String,
    #[serde(default)]
    damaged: u32,
}

enum Received {
    Done(Box<Case>),
    NotFound,
    NotUnloaded,
    Duplicate,
    SomeoneElses(u64),
    TooManyDamaged(u32),
}

/// Receive a case: its good units into the tote, damaged ones to Problem Solve.
///
/// - 200 with the case; 404 unknown; 409 still on the truck, already received, or another
///   receiver has it; 422 more damaged units than the case holds.
async fn receive(
    State(dock): State<Dock>,
    Path(case_id): Path<String>,
    Json(request): Json<ReceiveRequest>,
) -> Response {
    let tote_id = match valid_id("tote_id", &request.tote_id) {
        Ok(id) => id.to_uppercase(),
        Err(r) => return r,
    };
    let outcome = with_retries(|| {
        try_receive(
            &dock,
            &case_id,
            request.receiver_id,
            &tote_id,
            request.damaged,
        )
    })
    .await;
    match outcome {
        Ok(Received::Done(case)) => Json(CaseRow::from(*case)).into_response(),
        Ok(Received::NotFound) => error(StatusCode::NOT_FOUND, format!("no case {case_id}")),
        Ok(Received::NotUnloaded) => error(StatusCode::CONFLICT, "that case is still on the truck"),
        Ok(Received::Duplicate) => error(StatusCode::CONFLICT, "already received"),
        Ok(Received::SomeoneElses(other)) => error(
            StatusCode::CONFLICT,
            format!("receiver {other} is receiving that case"),
        ),
        Ok(Received::TooManyDamaged(quantity)) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the case only holds {quantity} units"),
        ),
        Err(e) => ApiError::from(e).into_response(),
    }
}

async fn try_receive(
    dock: &Dock,
    case_id: &str,
    receiver_id: u64,
    tote_id: &str,
    damaged: u32,
) -> Result<Received, OutboxError> {
    let mut uow = dock.outbox.begin().await?;
    let Some(case) = dock
        .cases()
        .find_one(doc! { "_id": case_id })
        .session(uow.session())
        .await?
    else {
        uow.abort().await;
        return Ok(Received::NotFound);
    };
    let refusal = match case.status {
        CaseStatus::OnTruck => Some(Received::NotUnloaded),
        CaseStatus::Received => Some(Received::Duplicate),
        CaseStatus::Receiving if case.receiver_id != Some(receiver_id) => {
            Some(Received::SomeoneElses(case.receiver_id.unwrap_or_default()))
        }
        _ if damaged > case.quantity => Some(Received::TooManyDamaged(case.quantity)),
        _ => None,
    };
    if let Some(refusal) = refusal {
        uow.abort().await;
        return Ok(refusal);
    }

    let now = Utc::now();
    let now_bson = DateTime::from_millis(now.timestamp_millis());
    let receipt_id = uuid::Uuid::new_v4().to_string();
    let received = dock
        .cases()
        .find_one_and_update(
            doc! { "_id": case_id, "status": { "$in": ["on_dock", "receiving"] } },
            doc! { "$set": {
                "status": "received",
                "receiver_id": receiver_id as i64,
                "claimed_at": case.claimed_at.unwrap_or(now_bson),
                "received_at": now_bson,
                "tote_id": tote_id,
                "receipt_id": &receipt_id,
                "damaged": damaged as i64,
            } },
        )
        .return_document(ReturnDocument::After)
        .session(uow.session())
        .await?
        .ok_or_else(|| mongodb::error::Error::custom(format!("case {case_id} vanished")))?;

    dock.receipts()
        .insert_one(Receipt {
            receipt_id: receipt_id.clone(),
            shipment_id: case.shipment_id,
            sku: case.sku,
            quantity: case.quantity,
            damaged,
            received_by: receiver_id,
            received_at: now_bson,
            case_id: Some(case_id.to_string()),
            tote_id: Some(tote_id.to_string()),
        })
        .session(uow.session())
        .await?;

    let event = EventEnvelope::new(ItemsReceived {
        receipt_id: receipt_id.clone(),
        shipment_id: case.shipment_id,
        sku: case.sku,
        quantity: case.quantity - damaged,
        received_by: receiver_id,
        received_at: now,
        tote_id: Some(tote_id.to_string()),
    });
    if case.quantity > damaged {
        uow.publish(&event).await?;
    }
    if damaged > 0 {
        let problem = ProblemReported {
            problem_id: uuid::Uuid::new_v4().to_string(),
            source: ProblemSource::Receive,
            reason: ProblemReason::Damaged,
            detail: format!(
                "{damaged} damaged in case {case_id} (shipment {})",
                case.shipment_id
            ),
            receipt_id: receipt_id.clone(),
            sku: case.sku,
            quantity: damaged,
            reported_at: now,
        };
        // Same correlation id as the good units, so the whole case can be traced together.
        uow.publish(&EventEnvelope::caused_by(problem, &event))
            .await?;
    }
    uow.commit().await?;
    tracing::info!(
        case_id,
        receipt_id,
        sku = %case.sku,
        quantity = case.quantity,
        damaged,
        tote_id,
        receiver_id,
        "Received"
    );
    Ok(Received::Done(Box::new(received)))
}

// ── Summary ─────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct Summary {
    doors: usize,
    trucks_unloading: u64,
    trucks_in_yard: u64,
    trucks_departed_last_hour: u64,
    cases_on_trucks: u64,
    cases_on_dock: u64,
    cases_receiving: u64,
    active_receivers: u64,
    cases_received_last_hour: u64,
    units_received_last_hour: i64,
    oldest_on_dock_secs: Option<i64>,
}

/// Units of one SKU still on their way into the building.
#[derive(Serialize)]
struct InFlight {
    sku: Sku,
    units: i64,
}

/// `GET /api/cases/in-flight`: units per SKU in cases not yet received (on a truck, on the
/// dock, or open at a receiving station). What suppliers have sent that isn't in a tote yet.
async fn in_flight(State(dock): State<Dock>) -> ApiResult<Vec<InFlight>> {
    let rows: Vec<Document> = dock
        .cases()
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": { "status": { "$in": ["on_truck", "on_dock", "receiving"] } } },
            doc! { "$group": { "_id": "$sku", "units": { "$sum": { "$toLong": "$quantity" } } } },
        ])
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        rows.iter()
            .filter_map(|d| {
                Some(InFlight {
                    sku: d.get_str("_id").ok()?.parse().ok()?,
                    units: d.get_i64("units").ok()?,
                })
            })
            .collect(),
    ))
}

async fn summary(State(dock): State<Dock>) -> ApiResult<Summary> {
    let trucks = dock.trucks();
    let cases = dock.cases();
    let units_received_last_hour = dock
        .receipts()
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": { "received_at": { "$gte": seconds_ago(3600) } } },
            doc! { "$group": { "_id": null, "units": { "$sum": { "$toLong": "$quantity" } } } },
        ])
        .await?
        .try_next()
        .await?
        .and_then(|d| d.get_i64("units").ok())
        .unwrap_or(0);
    let oldest = cases
        .find_one(doc! { "status": "on_dock" })
        .sort(doc! { "unloaded_at": 1 })
        .await?;
    Ok(Json(Summary {
        doors: dock.doors.len(),
        trucks_unloading: trucks
            .count_documents(doc! { "status": "unloading" })
            .await?,
        trucks_in_yard: trucks.count_documents(doc! { "status": "yard" }).await?,
        trucks_departed_last_hour: trucks
            .count_documents(doc! { "departed_at": { "$gte": seconds_ago(3600) } })
            .await?,
        cases_on_trucks: cases.count_documents(doc! { "status": "on_truck" }).await?,
        cases_on_dock: cases.count_documents(doc! { "status": "on_dock" }).await?,
        cases_receiving: cases
            .count_documents(doc! { "status": "receiving" })
            .await?,
        active_receivers: cases
            .distinct("receiver_id", doc! { "status": "receiving" })
            .await?
            .len() as u64,
        cases_received_last_hour: cases
            .count_documents(doc! { "received_at": { "$gte": seconds_ago(3600) } })
            .await?,
        units_received_last_hour,
        oldest_on_dock_secs: oldest
            .and_then(|c| c.unloaded_at)
            .map(|at| (DateTime::now().timestamp_millis() - at.timestamp_millis()) / 1000),
    }))
}
