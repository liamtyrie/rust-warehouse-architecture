//! Inventory: the system of record for how much of each SKU is where.
//!
//! - Consumes stock movements (currently `ItemStowed`), maintains per-bin and per-SKU balances
//!   plus an append-only ledger, and publishes `StockLevelChanged`.
//! - Allocates orders (`OrderPlaced`): reserves stock in specific bins and publishes
//!   `OrderAllocated`, or `OrderBackordered` if there isn't enough. Backorders are retried when
//!   their stock is stowed.
//!
//! - Takes picked units out of stock (`ItemPicked`), releasing their reservation.
//! - Handles short picks (`PickShorted`): releases the missing units' reservation and reserves
//!   them again elsewhere (`ReplacementAllocated` / `ReplacementBackordered`).
//! - Applies ICQA counts: holds a bin while it's counted (`CountRequested`), then corrects the
//!   books to the count (`BinCounted` → `StockAdjusted`) and retries what's waiting.
//!
//! As with stow, the outbox relay runs in-process.
//!
//! Subcommands: `setup` (indexes and topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8094), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod allocation;
mod api;
mod handler;
mod model;

use std::process::ExitCode;

use allocation::{AllocationRequest, Replacement};
use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use handler::{CountHandler, InventoryHandler, OrderHandler, PickHandler, ShortHandler};
use model::{BinStock, LedgerEntry, SkuStock};
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_inventory";
const CONSUMER_GROUP: &str = "inventory-service";
const ORDERS_CONSUMER_GROUP: &str = "inventory-service.orders";
const PICKS_CONSUMER_GROUP: &str = "inventory-service.picks";
const SHORTS_CONSUMER_GROUP: &str = "inventory-service.pick-exceptions";
const COUNTS_CONSUMER_GROUP: &str = "inventory-service.counts";
const HEALTH_PORT: u16 = 8094;

#[derive(Parser)]
#[command(about = "Inventory: stock balances and ledger")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Track stock until shut down (the default).
    Run,
}

#[tokio::main]
async fn main() -> ExitCode {
    common_runtime::init_logging();
    let result = match Cli::parse().command.unwrap_or(Command::Run) {
        Command::Setup => setup().await,
        Command::Run => run().await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn topics() -> Vec<TopicSpec> {
    topics::for_service(
        &[
            topics::STOCK_LEVEL_CHANGED,
            topics::ORDER_ALLOCATIONS,
            topics::STOCK_ADJUSTMENTS,
        ],
        &[
            topics::ITEM_STOWED,
            topics::ORDER_PLACED,
            topics::ITEM_PICKED,
            topics::PICK_EXCEPTIONS,
            topics::BIN_COUNTS,
        ],
    )
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<BinStock>("bin_stock")
        .create_indexes([
            IndexModel::builder().keys(doc! { "sku": 1 }).build(),
            IndexModel::builder().keys(doc! { "bin_id": 1 }).build(),
        ])
        .await?;
    db.collection::<LedgerEntry>("ledger")
        .create_indexes([
            IndexModel::builder()
                .keys(doc! { "sku": 1, "occurred_at": 1 })
                .build(),
            // Recent movements, for the dashboard.
            IndexModel::builder()
                .keys(doc! { "occurred_at": -1 })
                .build(),
            // Picks from a bin after a count of it, which a late count must allow for.
            IndexModel::builder()
                .keys(doc! { "sku": 1, "bin_id": 1, "reason": 1, "event_at": 1 })
                .build(),
        ])
        .await?;
    db.collection::<SkuStock>("sku_stock")
        .create_index(IndexModel::builder().keys(doc! { "on_hand": -1 }).build())
        .await?;
    db.collection::<AllocationRequest>("allocations")
        .create_indexes([
            // Backorders, oldest first.
            IndexModel::builder()
                .keys(doc! { "status": 1, "placed_at": 1 })
                .build(),
            // Backorders waiting for a SKU, retried when it's stowed.
            IndexModel::builder()
                .keys(doc! { "lines.sku": 1, "status": 1, "placed_at": 1 })
                .build(),
        ])
        .await?;
    db.collection::<Replacement>("replacements")
        .create_index(
            // Waiting replacements for a SKU, oldest first.
            IndexModel::builder()
                .keys(doc! { "sku": 1, "status": 1, "requested_at": 1 })
                .build(),
        )
        .await?;
    TopicAdmin::new(&KafkaConfig::from_env())?
        .ensure_topics(&topics())
        .await?;
    tracing::info!("Setup complete");
    Ok(())
}

async fn run() -> Result<(), BoxError> {
    let shutdown = shutdown_token();
    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    let kafka = KafkaConfig::from_env();

    // One producer for the service, shared by the relay and the consumer's dead-lettering.
    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox.clone(), producer.clone(), RelayConfig::default());
    let consumer = EventConsumer::new(
        &kafka,
        topics::ITEM_STOWED,
        CONSUMER_GROUP,
        Box::new(InventoryHandler::new(outbox.clone())),
        producer.clone(),
    )?;
    let orders = EventConsumer::new(
        &kafka,
        topics::ORDER_PLACED,
        ORDERS_CONSUMER_GROUP,
        Box::new(OrderHandler::new(outbox.clone())),
        producer.clone(),
    )?;
    let picks = EventConsumer::new(
        &kafka,
        topics::ITEM_PICKED,
        PICKS_CONSUMER_GROUP,
        Box::new(PickHandler(InventoryHandler::new(outbox.clone()))),
        producer.clone(),
    )?;
    let shorts = EventConsumer::new(
        &kafka,
        topics::PICK_EXCEPTIONS,
        SHORTS_CONSUMER_GROUP,
        Box::new(ShortHandler(InventoryHandler::new(outbox.clone()))),
        producer.clone(),
    )?;
    let counts = EventConsumer::new(
        &kafka,
        topics::BIN_COUNTS,
        COUNTS_CONSUMER_GROUP,
        Box::new(CountHandler(InventoryHandler::new(outbox))),
        producer,
    )?;

    let health = Health::new("inventory-service");
    health.watch(
        "mongodb",
        checks::INTERVAL,
        &shutdown,
        checks::mongo(db.clone()),
    );
    health.watch(
        "kafka",
        checks::INTERVAL,
        &shutdown,
        checks::kafka(&kafka, topics().into_iter().map(|t| t.name).collect())?,
    );
    health.mark_started();
    tracing::info!(topic = topics::ITEM_STOWED, "Inventory service started");

    run_components(
        &shutdown,
        vec![
            Component::new(
                "health",
                health.serve_with(
                    api::routes(db),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("item-stowed consumer", consumer.start(&shutdown)),
            Component::new("order-placed consumer", orders.start(&shutdown)),
            Component::new("item-picked consumer", picks.start(&shutdown)),
            Component::new("pick-exceptions consumer", shorts.start(&shutdown)),
            Component::new("bin-counts consumer", counts.start(&shutdown)),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
