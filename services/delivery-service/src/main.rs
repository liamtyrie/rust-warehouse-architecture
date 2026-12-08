//! Large-item delivery: the two-person partner's hub, its vans and their routes.
//!
//! - Consumes `TrailerDeparted`. A two-person trailer's manifest books its parcels in as on
//!   their way to the hub (Amazon Logistics trailers are ignored).
//! - `POST /api/linehaul/{id}/arrive`: the trailer reaches the hub. Parcels whose postcode is
//!   in one of the areas wait for a route; the rest go to exceptions.
//! - `POST /api/routes/plan`: sort the waiting parcels into one van per area, oldest first
//!   while they fit, and plan each van's route (stop 1, 2, 3...).
//! - `POST /api/routes/{id}/start`, `POST /api/routes/{id}/stops/{seq}/complete`: the crew
//!   sets off, then reports each stop delivered (installed, old one recycled) or failed.
//! - `GET /api/tracking/{tracking number or order id}`: where a customer is in the queue.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8101), `DELIVERY_CONFIG` (default
//! `config/delivery.toml`), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod config;
mod handler;
mod hub;
mod model;
mod planner;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::Outbox;
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use config::DeliveryConfig;
use handler::ManifestIntake;
use hub::Hub;
use model::{Linehaul, Parcel, Route};
use mongodb::options::IndexOptions;
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_delivery";
const CONSUMER_GROUP: &str = "delivery-service";
const HEALTH_PORT: u16 = 8101;

#[derive(Parser)]
#[command(about = "Large-item delivery: the partner's hub, van routes and tracking")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Run the hub until shut down (the default).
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
    topics::for_service(&[], &[topics::TRAILER_DEPARTED])
}

fn load_config() -> Result<DeliveryConfig, BoxError> {
    let path: PathBuf = std::env::var("DELIVERY_CONFIG")
        .unwrap_or_else(|_| "config/delivery.toml".into())
        .into();
    Ok(DeliveryConfig::load(&path)?)
}

async fn setup() -> Result<(), BoxError> {
    load_config()?;
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<Linehaul>("linehaul")
        .create_indexes([
            IndexModel::builder()
                .keys(doc! { "status": 1, "departed_at": -1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "departed_at": -1 })
                .build(),
        ])
        .await?;
    db.collection::<Parcel>("parcels")
        .create_indexes([
            IndexModel::builder()
                .keys(doc! { "trailer_id": 1, "status": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "van": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "tracking_number": 1 })
                .build(),
            IndexModel::builder().keys(doc! { "order_id": 1 }).build(),
            IndexModel::builder()
                .keys(doc! { "route_id": 1, "status": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "updated_at": -1 })
                .build(),
        ])
        .await?;
    db.collection::<Route>("routes")
        .create_indexes([
            // One route on the go per van.
            IndexModel::builder()
                .keys(doc! { "van": 1 })
                .options(
                    IndexOptions::builder()
                        .name("one_active_route_per_van".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "active": true })
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! { "van": 1, "planned_at": -1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "planned_at": -1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "completed_at": -1 })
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
    let config = load_config()?;
    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    let kafka = KafkaConfig::from_env();
    tracing::info!(
        depot = config.depot.name,
        vans = config.areas.len(),
        usable_m3 = config.vans.usable_m3(),
        max_weight_kg = config.vans.max_weight_kg,
        max_stops = config.vans.max_stops,
        "Delivery service started"
    );
    let hub = Hub::new(outbox, config);

    let producer = EventProducer::new(&kafka)?;
    let consumer = EventConsumer::new(
        &kafka,
        topics::TRAILER_DEPARTED,
        CONSUMER_GROUP,
        Box::new(ManifestIntake::new(hub.clone())),
        producer,
    )?;

    let health = Health::new("delivery-service");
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

    run_components(
        &shutdown,
        vec![
            Component::new(
                "http",
                health.serve_with(api::routes(hub), port_from_env(HEALTH_PORT), shutdown.clone()),
            ),
            Component::new("trailer-departed consumer", consumer.start(&shutdown)),
        ],
    )
    .await
}
