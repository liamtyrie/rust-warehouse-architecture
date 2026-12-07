//! Simulates associates scanning deliveries at the dock doors.
//!
//! Each scan writes a `Receipt` and an `ItemsReceived` event to the outbox in a single MongoDB
//! transaction. Nothing here talks to Kafka; the `inbound-relay` service publishes the events.
//!
//! Runs to completion (a Kubernetes Job). On SIGTERM it stops between scans: each scan is one
//! transaction, so nothing is left half-written.
//!
//! Environment:
//! - `SCAN_DELAY_MS`  max pause between scans (default 9000; set to 0 to run flat out)
//! - `INBOUND_CSV`    path to the delivery manifest (default: seed/inbound-stock.csv)
//! - `SHIFTS`         shifts to run back to back (default 1; ~100 scans each). Raise it, or
//!   run several copies (one per dock door), to put the downstream services under load.

use std::time::Duration;

use chrono::Utc;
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
            let (selected_rows, delays): (Vec<&CsvRow>, Vec<u64>) = {
                let mut rng = rand::rng();
                let row_count: usize = rng.random_range(5..=10);
                csv_rows
                    .sample(&mut rng, row_count)
                    .map(|row| (row, rng.random_range(max_delay_ms / 3..=max_delay_ms)))
                    .unzip()
            };

            for (row, delay) in selected_rows.into_iter().zip(delays) {
                let receipt_id = receive(&outbox, &receipts, row, associate_id).await?;
                tracing::info!(
                    receipt_id,
                    shipment_id = row.shipment_id,
                    sku = row.product_id,
                    quantity = row.quantity,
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
) -> OutboxResult<String> {
    let event = ItemsReceived {
        receipt_id: Uuid::new_v4().to_string(),
        shipment_id: row.shipment_id,
        sku: row.product_id,
        quantity: row.quantity,
        received_by: associate_id,
        received_at: Utc::now(),
    };

    let mut attempt = 1;
    loop {
        match try_receive(outbox, receipts, &event).await {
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
) -> OutboxResult<()> {
    let mut uow = outbox.begin().await?;

    let receipt = Receipt {
        receipt_id: event.receipt_id.clone(),
        shipment_id: event.shipment_id,
        sku: event.sku,
        quantity: event.quantity,
        received_by: event.received_by,
        received_at: DateTime::from_millis(event.received_at.timestamp_millis()),
    };
    receipts.insert_one(&receipt).session(uow.session()).await?;
    uow.publish(&EventEnvelope::new(event.clone())).await?;
    uow.commit().await
}
