//! Simulates associates scanning deliveries at the dock doors.
//!
//! Each scan writes a `Receipt` and its events to the outbox in a single MongoDB transaction:
//! `ItemsReceived` for the good units, and `ProblemReported` for any found damaged. Nothing here talks to Kafka; the `inbound-relay` service publishes the events.
//!
//! Runs to completion (a Kubernetes Job). On SIGTERM it stops between scans: each scan is one
//! transaction, so nothing is left half-written.
//!
//! Environment:
//! - `SCAN_DELAY_MS`  max pause between scans (default 9000; set to 0 to run flat out)
//! - `INBOUND_CSV`    path to the delivery manifest (default: seed/inbound-stock.csv)
//! - `DAMAGE_RATE`    share of scans that find damaged units (default 0.02). Damaged units go
//!   to Problem Solve; the rest of the scan carries on to stow.
//! - `SHIFTS`         shifts to run back to back (default 1; ~100 scans each). Raise it, or
//!   run several copies (one per dock door), to put the downstream services under load.

use std::time::Duration;

use chrono::Utc;
use common_events::problem_solve::{ProblemReason, ProblemReported, ProblemSource};
use common_events::{inbound::ItemsReceived, EventEnvelope};
use common_outbox::{Outbox, OutboxResult};
use csv::ReaderBuilder;
use model::{CsvRow, Receipt};
use mongodb::{bson::DateTime, Collection};
use rand::seq::IndexedRandom;
use rand::RngExt;
use tokio::time::sleep;
use uuid::Uuid;

pub mod model;

const DB_NAME: &str = "warehouse_inbound";
const MAX_TRANSACTION_ATTEMPTS: u32 = 5;

/// Ids of the associates working the dock.
const ASSOCIATE_IDS: [u64; 13] = [
    16349, 17899, 17455, 20778, 13447, 20865, 17745, 18752, 16334, 16577, 17889, 13887, 12227,
];

#[tokio::main]
async fn main() -> Result<(), common_runtime::BoxError> {
    common_runtime::init_logging();
    let shutdown = common_runtime::shutdown_token();

    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    let receipts: Collection<Receipt> = db.collection("receipts");

    let csv_path = std::env::var("INBOUND_CSV").unwrap_or_else(|_| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../seed/inbound-stock.csv").into()
    });
    let max_delay_ms: u64 = std::env::var("SCAN_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(9000);
    let damage_rate: f64 = std::env::var("DAMAGE_RATE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.02_f64)
        .clamp(0.0, 1.0);
    let shifts: u32 = std::env::var("SHIFTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    let csv_rows: Vec<CsvRow> = ReaderBuilder::new()
        .has_headers(true)
        .from_path(&csv_path)?
        .deserialize()
        .collect::<Result<_, _>>()?;

    if csv_rows.is_empty() {
        tracing::warn!("No data found in {csv_path}");
        return Ok(());
    }

    for shift in 1..=shifts {
        tracing::info!(shift, of = shifts, "Shift starting");
        for associate_id in ASSOCIATE_IDS {
            tracing::info!(associate_id, "Associate starting at the dock");

            // Pick the rows up-front: `ThreadRng` can't be held across an `.await`.
            let scans: Vec<(&CsvRow, u32, u64)> = {
                let mut rng = rand::rng();
                let row_count: usize = rng.random_range(5..=10);
                csv_rows
                    .sample(&mut rng, row_count)
                    .map(|row| {
                        // A few units of a scan, now and then, are found damaged.
                        let damaged = if row.quantity > 0 && rng.random_bool(damage_rate) {
                            rng.random_range(1..=row.quantity.min(5))
                        } else {
                            0
                        };
                        let delay = rng.random_range(max_delay_ms / 3..=max_delay_ms);
                        (row, damaged, delay)
                    })
                    .collect()
            };

            for (row, damaged, delay) in scans {
                let receipt_id = receive(&outbox, &receipts, row, associate_id, damaged).await?;
                tracing::info!(
                    receipt_id,
                    shipment_id = row.shipment_id,
                    sku = row.product_id,
                    quantity = row.quantity,
                    damaged,
                    "Scanned"
                );

                tokio::select! {
                    _ = shutdown.cancelled() => {
                        tracing::info!("Stopped early on shutdown request");
                        return Ok(());
                    }
                    _ = sleep(Duration::from_millis(delay)) => {}
                }
            }
        }
    }

    tracing::info!("All deliveries scanned");
    Ok(())
}

/// Record a scan: the receipt and its event are committed together or not at all.
/// Retries the whole transaction if MongoDB reports a transient error.
async fn receive(
    outbox: &Outbox,
    receipts: &Collection<Receipt>,
    row: &CsvRow,
    associate_id: u64,
    damaged: u32,
) -> OutboxResult<String> {
    let event = ItemsReceived {
        receipt_id: Uuid::new_v4().to_string(),
        shipment_id: row.shipment_id,
        sku: row.product_id,
        quantity: row.quantity - damaged,
        received_by: associate_id,
        received_at: Utc::now(),
    };

    let mut attempt = 1;
    loop {
        match try_receive(outbox, receipts, &event, damaged).await {
            Err(e) if e.is_transient() && attempt < MAX_TRANSACTION_ATTEMPTS => {
                tracing::warn!(attempt, "Transient transaction error, retrying: {e}");
                attempt += 1;
            }
            result => return result.map(|()| event.receipt_id),
        }
    }
}

async fn try_receive(
    outbox: &Outbox,
    receipts: &Collection<Receipt>,
    event: &ItemsReceived,
    damaged: u32,
) -> OutboxResult<()> {
    let mut uow = outbox.begin().await?;

    let receipt = Receipt {
        receipt_id: event.receipt_id.clone(),
        shipment_id: event.shipment_id,
        sku: event.sku,
        quantity: event.quantity + damaged,
        damaged,
        received_by: event.received_by,
        received_at: DateTime::from_millis(event.received_at.timestamp_millis()),
    };
    receipts.insert_one(&receipt).session(uow.session()).await?;
    let received = EventEnvelope::new(event.clone());
    if event.quantity > 0 {
        uow.publish(&received).await?;
    }
    if damaged > 0 {
        let problem = ProblemReported {
            problem_id: Uuid::new_v4().to_string(),
            source: ProblemSource::Receive,
            reason: ProblemReason::Damaged,
            detail: format!(
                "{damaged} damaged on arrival (shipment {})",
                event.shipment_id
            ),
            receipt_id: event.receipt_id.clone(),
            sku: event.sku,
            quantity: damaged,
            reported_at: event.received_at,
        };
        // Same correlation id as the good units, so the whole scan can be traced together.
        uow.publish(&EventEnvelope::caused_by(problem, &received))
            .await?;
    }
    uow.commit().await
}
