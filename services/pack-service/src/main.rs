//! Packing: picked totes in, labelled packages out.
//!
//! - Consumes `OrderPicked` (with what's in each tote) and queues the order for pack.
//! - Keeps a copy of the catalog (sizes, weights, fragile, hazmat) to choose cartons.
//! - Packers claim orders over HTTP. Packing an order puts its units into the recommended
//!   cartons, prints a label per package (carrier and tracking number) and publishes
//!   `OrderPacked`.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8099), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod cartons;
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
use handler::{PickedIntake, ProductReplicaHandler};
use model::PackJob;
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_packing";
const CONSUMER_GROUP: &str = "pack-service";
const CATALOG_CONSUMER_GROUP: &str = "pack-service.catalog";
const HEALTH_PORT: u16 = 8099;

#[derive(Parser)]
#[command(about = "Packing: cartons, labels and OrderPacked")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Serve pack stations until shut down (the default).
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
        &[topics::ORDER_PACKED],
        &[topics::ORDER_PICKING, topics::PRODUCT_DETAILS_CHANGED],
    )
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<PackJob>("pack_jobs")
        .create_indexes([
            // The queue, oldest picked first.
            IndexModel::builder()
                .keys(doc! { "status": 1, "picked_at": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "packer_id": 1, "status": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "packed_at": -1 })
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
    let picked = EventConsumer::new(
        &kafka,
        topics::ORDER_PICKING,
        CONSUMER_GROUP,
        Box::new(PickedIntake::new(db.collection("pack_jobs"))),
        producer.clone(),
    )?;
    let catalog = EventConsumer::new(
        &kafka,
        topics::PRODUCT_DETAILS_CHANGED,
        CATALOG_CONSUMER_GROUP,
        Box::new(ProductReplicaHandler::new(db.collection("products"))),
        producer,
    )?;

    let health = Health::new("pack-service");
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
    tracing::info!("Pack service started");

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
            Component::new("order-progress consumer", picked.start(&shutdown)),
            Component::new("catalog consumer", catalog.start(&shutdown)),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
