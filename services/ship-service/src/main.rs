//! Shipping: labelled packages onto carriers' trailers, and out of the building.
//!
//! - Consumes `OrderPacked`. Each package goes onto the trailer loading at its carrier's door
//!   (one per carrier; a new one is opened as needed): Amazon Logistics at `DOOR-01`, the
//!   two-person large-item partner at `DOOR-02`.
//! - Consumes `OrderPlaced` for the delivery services customers chose (installation,
//!   recycling), so each large item's package says what the crew is to do.
//! - A trailer leaves when it's full, or when someone sends it early
//!   (`POST /api/trailers/{id}/depart`), or else: an Amazon Logistics trailer when it has been
//!   at the door for the departure interval; the partner's trailer at the next of its scheduled
//!   times, local time (the nightly trunk to their hub, 20:00 by default). When an order's last
//!   package leaves, `OrderShipped` is published.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8100), `TRAILER_CAPACITY` (packages per Amazon Logistics
//! trailer, default 150), `TWO_PERSON_CAPACITY` (large items per partner trailer, default 150),
//! `TRAILER_DEPARTURE_SECS` (default 300), `TWO_PERSON_DEPARTS` (comma-separated local times,
//! default "20:00"), `SITE_TIMEZONE` (default Europe/London), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod dock;
mod handler;
mod model;

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use dock::{Dock, Settings};
use handler::{PackedIntake, ServicesIntake};
use model::{LoadedPackage, Shipment, Trailer};
use mongodb::options::IndexOptions;
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_shipping";
const CONSUMER_GROUP: &str = "ship-service";
const SERVICES_CONSUMER_GROUP: &str = "ship-service.orders";
const HEALTH_PORT: u16 = 8100;

#[derive(Parser)]
#[command(about = "Shipping: trailers at the dock doors, departures and OrderShipped")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Load and dispatch trailers until shut down (the default).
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
        &[topics::ORDER_SHIPPED, topics::TRAILER_DEPARTED],
        &[topics::ORDER_PACKED, topics::ORDER_PLACED],
    )
}

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<Trailer>("trailers")
        .create_indexes([
            // One trailer loading per carrier.
            IndexModel::builder()
                .keys(doc! { "carrier": 1 })
                .options(
                    IndexOptions::builder()
                        .name("one_loading_trailer_per_carrier".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "status": "loading" })
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "departs_at": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "departed_at": -1 })
                .build(),
        ])
        .await?;
    db.collection::<LoadedPackage>("packages")
        .create_indexes([
            IndexModel::builder()
                .keys(doc! { "trailer_id": 1, "loaded_at": -1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "order_id": 1, "skus": 1 })
                .build(),
            IndexModel::builder().keys(doc! { "status": 1 }).build(),
            IndexModel::builder()
                .keys(doc! { "departed_at": -1 })
                .build(),
        ])
        .await?;
    db.collection::<Shipment>("shipments")
        .create_indexes([
            IndexModel::builder().keys(doc! { "status": 1 }).build(),
            IndexModel::builder()
                .keys(doc! { "shipped_at": -1 })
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
    let settings = Settings {
        capacity: env_or("TRAILER_CAPACITY", 150_u32).max(1),
        two_person_capacity: env_or("TWO_PERSON_CAPACITY", 150_u32).max(1),
        departure_after: Duration::from_secs(env_or("TRAILER_DEPARTURE_SECS", 300_u64).max(1)),
        two_person_departs: common_runtime::site_time::parse_times(
            &std::env::var("TWO_PERSON_DEPARTS").unwrap_or_else(|_| "20:00".into()),
        )?,
    };
    let dock = Dock::new(outbox.clone(), settings.clone());

    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox.clone(), producer.clone(), RelayConfig::default());
    let consumer = EventConsumer::new(
        &kafka,
        topics::ORDER_PACKED,
        CONSUMER_GROUP,
        Box::new(PackedIntake::new(dock.clone())),
        producer.clone(),
    )?;
    let services_consumer = EventConsumer::new(
        &kafka,
        topics::ORDER_PLACED,
        SERVICES_CONSUMER_GROUP,
        Box::new(ServicesIntake::new(dock.clone())),
        producer,
    )?;

    let health = Health::new("ship-service");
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
    tracing::info!(
        capacity = settings.capacity,
        two_person_capacity = settings.two_person_capacity,
        departure_secs = settings.departure_after.as_secs(),
        two_person_departs = ?settings.two_person_departs.iter().map(|t| t.format("%H:%M").to_string()).collect::<Vec<_>>(),
        "Ship service started"
    );

    let departures = dock.clone();
    run_components(
        &shutdown,
        vec![
            Component::new(
                "http",
                health.serve_with(
                    api::routes(dock),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("order-packed consumer", consumer.start(&shutdown)),
            Component::new("order-placed consumer", services_consumer.start(&shutdown)),
            Component::new("departures", {
                let shutdown = shutdown.clone();
                async move {
                    departures.run_departures(&shutdown).await;
                    Ok::<_, BoxError>(())
                }
            }),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
