//! ICQA (Inventory Control and Quality Assurance): keeping the books honest by counting.
//!
//! - Consumes `PickShorted`: a picker found fewer units than the books said, so the bin + SKU
//!   is counted. Raising a count publishes `CountRequested` (inventory holds the bin).
//!   Further shorts in the same place join the open count.
//! - Counters claim counts over HTTP and count blind (they're never told what to expect).
//!   Submitting publishes `BinCounted`; inventory corrects its books to it.
//! - Consumes inventory's `StockAdjusted` to record each count's variance.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8098), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod handler;
mod model;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use handler::{AdjustmentIntake, ShortIntake};
use model::CountTask;
use mongodb::options::IndexOptions;
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_icqa";
const CONSUMER_GROUP: &str = "icqa-service";
const ADJUSTMENTS_CONSUMER_GROUP: &str = "icqa-service.adjustments";
const HEALTH_PORT: u16 = 8098;

#[derive(Parser)]
#[command(about = "ICQA: counts that keep inventory's books matching the shelves")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Raise and serve counts until shut down (the default).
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
        &[topics::BIN_COUNTS],
        &[topics::PICK_EXCEPTIONS, topics::STOCK_ADJUSTMENTS],
    )
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<CountTask>("counts")
        .create_indexes([
            // At most one unfinished count per bin + SKU.
            IndexModel::builder()
                .keys(doc! { "bin_id": 1, "sku": 1 })
                .options(
                    IndexOptions::builder()
                        .name("one_open_count".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "open": true })
                        .build(),
                )
                .build(),
            // The queue, oldest first.
            IndexModel::builder()
                .keys(doc! { "status": 1, "created_at": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "counter_id": 1, "status": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "counted_at": -1 })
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
    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    let kafka = KafkaConfig::from_env();

    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox.clone(), producer.clone(), RelayConfig::default());
    let shorts = EventConsumer::new(
        &kafka,
        topics::PICK_EXCEPTIONS,
        CONSUMER_GROUP,
        Box::new(ShortIntake::new(outbox.clone())),
        producer.clone(),
    )?;
    let adjustments = EventConsumer::new(
        &kafka,
        topics::STOCK_ADJUSTMENTS,
        ADJUSTMENTS_CONSUMER_GROUP,
        Box::new(AdjustmentIntake::new(&outbox)),
        producer,
    )?;

    let health = Health::new("icqa-service");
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
    tracing::info!("ICQA service started");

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
            Component::new("pick-exceptions consumer", shorts.start(&shutdown)),
            Component::new("adjustments consumer", adjustments.start(&shutdown)),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
