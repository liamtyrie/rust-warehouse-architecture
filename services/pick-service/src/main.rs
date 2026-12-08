//! Picking: taking allocated stock out of its bins and into each order's tote.
//!
//! - Consumes `OrderAllocated` and turns each order's bin reservations into pick tasks,
//!   positioned on the pick path (an S-shaped walk through the layout).
//! - Pickers claim a pick list over HTTP: several whole orders, one tote each, sorted into one
//!   walk. Each confirmed pick publishes `ItemPicked`; an order's last pick publishes
//!   `OrderPicked`. Starting an order publishes `OrderPickingStarted`.
//! - A short pick (fewer units in the bin than asked for) publishes `PickShorted`. When
//!   inventory reserves the missing units elsewhere (`ReplacementAllocated`), they become new
//!   tasks and the order goes back in the queue, to be finished in another tote.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8097), `WAREHOUSE_CONFIG` (layout, for the pick path),
//! `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod handler;
mod model;
mod path;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_layout::WarehouseConfig;
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use handler::AllocationIntake;
use model::{PickList, PickOrder, PickTask};
use mongodb::{bson::doc, IndexModel};
use path::PickPath;

const DB_NAME: &str = "warehouse_picking";
const CONSUMER_GROUP: &str = "pick-service";
const HEALTH_PORT: u16 = 8097;

#[derive(Parser)]
#[command(about = "Picking: pick lists, pick paths and confirmed picks")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Serve pick lists until shut down (the default).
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
            topics::ITEM_PICKED,
            topics::ORDER_PICKING,
            topics::PICK_EXCEPTIONS,
        ],
        &[topics::ORDER_ALLOCATIONS],
    )
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<PickTask>("pick_tasks")
        .create_indexes([
            // A list's tasks in walk order.
            IndexModel::builder()
                .keys(doc! { "pick_list_id": 1, "sequence": 1 })
                .build(),
            // An order's pending tasks, when it's put on a list.
            IndexModel::builder()
                .keys(doc! { "order_id": 1, "status": 1 })
                .build(),
            // Recent picks.
            IndexModel::builder()
                .keys(doc! { "status": 1, "picked_at": -1 })
                .build(),
        ])
        .await?;
    db.collection::<PickOrder>("pick_orders")
        .create_indexes([
            // The waiting queue, oldest first.
            IndexModel::builder()
                .keys(doc! { "status": 1, "allocated_at": 1 })
                .build(),
            IndexModel::builder().keys(doc! { "picked_at": -1 }).build(),
            IndexModel::builder()
                .keys(doc! { "pending_replacements": 1 })
                .build(),
        ])
        .await?;
    db.collection::<PickList>("pick_lists")
        .create_indexes([
            IndexModel::builder()
                .keys(doc! { "picker_id": 1, "status": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "created_at": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "completed_at": -1 })
                .build(),
        ])
        .await?;
    TopicAdmin::new(&KafkaConfig::from_env())?
        .ensure_topics(&topics())
        .await?;
    tracing::info!("Setup complete");
    Ok(())
}

async fn run() -> Result<(), BoxError> {
    let shutdown = shutdown_token();
    let path = PickPath::from_config(&WarehouseConfig::from_env()?)?;
    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    let kafka = KafkaConfig::from_env();

    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox.clone(), producer.clone(), RelayConfig::default());
    let consumer = EventConsumer::new(
        &kafka,
        topics::ORDER_ALLOCATIONS,
        CONSUMER_GROUP,
        Box::new(AllocationIntake::new(outbox.clone(), path.clone())),
        producer,
    )?;

    let health = Health::new("pick-service");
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
    tracing::info!(bins = path.len(), "Pick service started");

    run_components(
        &shutdown,
        vec![
            Component::new(
                "http",
                health.serve_with(
                    api::routes(outbox),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("allocations consumer", consumer.start(&shutdown)),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
