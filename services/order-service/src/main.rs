//! Orders: where outbound work starts.
//!
//! - `POST /api/orders` accepts an order (what a website's checkout would call), checks its SKUs
//!   against a local copy of the catalog, and writes the order and `OrderPlaced` in one
//!   transaction.
//! - Inventory answers on `inventory.order-allocations` with `OrderAllocated` (stock reserved in
//!   specific bins) or `OrderBackordered` (not enough stock yet; inventory retries when it
//!   arrives). Picking then reports `OrderPickingStarted` and `OrderPicked`, pack
//!   `OrderPacked` and ship `OrderShipped`. The order's status follows.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8096), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod catalog;
mod handler;
mod model;
mod outbound;
mod picking;

use std::process::ExitCode;

use catalog::ProductReplicaHandler;
use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use handler::AllocationHandler;
use model::Order;
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_orders";
const CONSUMER_GROUP: &str = "order-service";
const CATALOG_CONSUMER_GROUP: &str = "order-service.catalog";
const PICKING_CONSUMER_GROUP: &str = "order-service.picking";
const PACKING_CONSUMER_GROUP: &str = "order-service.packing";
const SHIPPING_CONSUMER_GROUP: &str = "order-service.shipping";
const HEALTH_PORT: u16 = 8096;

#[derive(Parser)]
#[command(about = "Orders: accepts customer orders and tracks their allocation")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Take orders until shut down (the default).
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
        &[topics::ORDER_PLACED],
        &[
            topics::PRODUCT_DETAILS_CHANGED,
            topics::ORDER_ALLOCATIONS,
            topics::ORDER_PICKING,
            topics::ORDER_PACKED,
            topics::ORDER_SHIPPED,
        ],
    )
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<Order>("orders")
        .create_indexes([
            IndexModel::builder()
                .keys(doc! { "status": 1, "placed_at": -1 })
                .build(),
            IndexModel::builder().keys(doc! { "placed_at": -1 }).build(),
            IndexModel::builder()
                .keys(doc! { "allocated_at": -1 })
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
    let allocations = EventConsumer::new(
        &kafka,
        topics::ORDER_ALLOCATIONS,
        CONSUMER_GROUP,
        Box::new(AllocationHandler::new(db.collection("orders"))),
        producer.clone(),
    )?;
    let catalog = EventConsumer::new(
        &kafka,
        topics::PRODUCT_DETAILS_CHANGED,
        CATALOG_CONSUMER_GROUP,
        Box::new(ProductReplicaHandler::new(db.collection("products"))),
        producer.clone(),
    )?;
    let picking = EventConsumer::new(
        &kafka,
        topics::ORDER_PICKING,
        PICKING_CONSUMER_GROUP,
        Box::new(picking::PickingHandler::new(db.collection("orders"))),
        producer.clone(),
    )?;
    let packing = EventConsumer::new(
        &kafka,
        topics::ORDER_PACKED,
        PACKING_CONSUMER_GROUP,
        Box::new(outbound::OutboundHandler::new(db.collection("orders"))),
        producer.clone(),
    )?;
    let shipping = EventConsumer::new(
        &kafka,
        topics::ORDER_SHIPPED,
        SHIPPING_CONSUMER_GROUP,
        Box::new(outbound::OutboundHandler::new(db.collection("orders"))),
        producer,
    )?;

    let health = Health::new("order-service");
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
    tracing::info!("Order service started");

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
            Component::new("allocations consumer", allocations.start(&shutdown)),
            Component::new("catalog consumer", catalog.start(&shutdown)),
            Component::new("picking consumer", picking.start(&shutdown)),
            Component::new("packing consumer", packing.start(&shutdown)),
            Component::new("shipping consumer", shipping.start(&shutdown)),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
