//! Stow (put-away). Received units arrive in totes (`ItemsReceived`); units Problem Solve
//! releases for restow (`ProblemResolved`) come back in totes too. Stowers claim totes at stow
//! stations over HTTP ([`station`]) and empty them into the bins stow suggests, publishing
//! `ItemStowed` as each put-away is confirmed. Units no bin can take go to Problem Solve
//! (`ProblemReported`). Bin space is freed as stock is picked (`ItemPicked`) and corrected when a
//! count adjusts the books (`StockAdjusted`).
//!
//! The outbox relay runs in-process alongside the consumers. They only share the database, so
//! the relay could equally be split out into its own service like `inbound-relay`.
//!
//! Subcommands (start-up work runs once as a Kubernetes Job, not in every replica, so replicas
//! can't race each other syncing the layout):
//! - `setup`: indexes, Kafka topics, and syncing bins with the site layout. Re-run whenever the
//!   layout changes.
//! - `run` (default): take in totes and serve stow stations until shut down.
//!
//! Environment: `WAREHOUSE_CONFIG` (layout file), `HEALTH_PORT` (default 8093), plus the usual
//! `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`, `RUST_LOG`.

mod api;
mod bins;
mod catalog;
mod handler;
mod model;
mod picks;
mod station;

use std::process::ExitCode;

use catalog::ProductReplicaHandler;
use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_layout::WarehouseConfig;
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use handler::{RestowHandler, StowHandler};
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_stow";
const CONSUMER_GROUP: &str = "stow-service";
const CATALOG_CONSUMER_GROUP: &str = "stow-service.catalog";
const RESTOW_CONSUMER_GROUP: &str = "stow-service.restow";
const PICKS_CONSUMER_GROUP: &str = "stow-service.picks";
const ADJUSTMENTS_CONSUMER_GROUP: &str = "stow-service.adjustments";
const HEALTH_PORT: u16 = 8093;

#[derive(Parser)]
#[command(about = "Stow: puts received stock away into bins")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and topics, and sync bins with the layout. Idempotent; run before `run`
    /// and whenever the layout changes.
    Setup,
    /// Stow until shut down (the default).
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
        &[topics::ITEM_STOWED, topics::PROBLEM_REPORTED],
        &[
            topics::ITEMS_RECEIVED,
            topics::PRODUCT_DETAILS_CHANGED,
            topics::PROBLEM_RESOLVED,
            topics::ITEM_PICKED,
            topics::STOCK_ADJUSTMENTS,
        ],
    )
}

async fn setup() -> Result<(), BoxError> {
    // Validate the layout before touching anything: a bad config should fail the Job, not
    // half-apply.
    let site = WarehouseConfig::from_env()?;
    let layout = site.bins()?;

    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    outbox.ensure_indexes().await?;

    let handler = StowHandler::new(outbox);
    // Before the layout sync, which would otherwise give old bins an empty `contents`.
    let backfilled =
        bins::backfill_contents(handler.bins(), &db.collection("stowed_items")).await?;
    if backfilled > 0 {
        tracing::info!(
            bins = backfilled,
            "Rebuilt per-SKU bin contents from stow history"
        );
    }
    let report = bins::sync_layout(handler.bins(), handler.bays(), &layout).await?;
    handler.bins().create_indexes(bins::indexes()).await?;
    handler
        .totes()
        .create_indexes(StowHandler::tote_indexes())
        .await?;
    db.collection::<model::StowedItem>("stowed_items")
        .create_indexes([
            IndexModel::builder().keys(doc! { "receipt_id": 1 }).build(),
            IndexModel::builder().keys(doc! { "sku": 1 }).build(),
            // Recent put-aways, for the dashboard.
            IndexModel::builder().keys(doc! { "stowed_at": -1 }).build(),
            IndexModel::builder().keys(doc! { "tote_id": 1 }).build(),
        ])
        .await?;
    tracing::info!(
        site = site.site.id,
        bins = layout.len(),
        bays_with_limits = report.bays,
        usable_m3 = layout.iter().map(|b| b.usable_volume_mm3).sum::<i64>() / 1_000_000_000,
        added = report.added,
        updated = report.updated,
        deactivated = report.deactivated,
        unchanged = report.unchanged,
        "Bin layout synchronised"
    );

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
    let handler = StowHandler::new(outbox.clone());

    if handler.bins().estimated_document_count().await? == 0 {
        return Err("no bins in the database: run `stow-service setup` first".into());
    }

    let products = handler.products().clone();
    let kafka = KafkaConfig::from_env();

    // One producer (one connection) for the whole service. Clones share it: the relay
    // publishes ItemStowed through it, and both consumers dead-letter through it.
    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox.clone(), producer.clone(), RelayConfig::default());
    let consumer = EventConsumer::new(
        &kafka,
        topics::ITEMS_RECEIVED,
        CONSUMER_GROUP,
        Box::new(handler.clone()),
        producer.clone(),
    )?;
    // Units Problem Solve has released back to stow ("restow" decisions).
    let restow_consumer = EventConsumer::new(
        &kafka,
        topics::PROBLEM_RESOLVED,
        RESTOW_CONSUMER_GROUP,
        Box::new(RestowHandler(handler.clone())),
        producer.clone(),
    )?;
    // Picked stock frees its bin space.
    let picks_consumer = EventConsumer::new(
        &kafka,
        topics::ITEM_PICKED,
        PICKS_CONSUMER_GROUP,
        Box::new(picks::PickHandler::new(outbox.clone())),
        producer.clone(),
    )?;
    // Counts that corrected the books correct bin space too.
    let adjustments_consumer = EventConsumer::new(
        &kafka,
        topics::STOCK_ADJUSTMENTS,
        ADJUSTMENTS_CONSUMER_GROUP,
        Box::new(picks::PickHandler::new(outbox.clone())),
        producer.clone(),
    )?;
    // Keeps the local product copy current. Separate consumer group, so catalog updates are
    // never stuck behind a slow stow.
    let catalog_consumer = EventConsumer::new(
        &kafka,
        topics::PRODUCT_DETAILS_CHANGED,
        CATALOG_CONSUMER_GROUP,
        Box::new(ProductReplicaHandler::new(products)),
        producer,
    )?;

    let health = Health::new("stow-service");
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
    tracing::info!(topic = topics::ITEMS_RECEIVED, "Stow service started");

    run_components(
        &shutdown,
        vec![
            Component::new(
                "health",
                health.serve_with(
                    api::routes(db).merge(station::routes(handler)),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("items-received consumer", consumer.start(&shutdown)),
            Component::new("catalog consumer", catalog_consumer.start(&shutdown)),
            Component::new("restow consumer", restow_consumer.start(&shutdown)),
            Component::new("picks consumer", picks_consumer.start(&shutdown)),
            Component::new(
                "adjustments consumer",
                adjustments_consumer.start(&shutdown),
            ),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
