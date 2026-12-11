//! Large-item delivery: the two-person partner's hub, its vans and their routes.
//!
//! - Consumes `TrailerDeparted`. A two-person trailer's manifest books its parcels in as on
//!   their way to the hub (Amazon Logistics trailers are ignored).
//! - Each evening at the schedule's `plan_at` (20:30), plans the next day's routes: the parcels
//!   on the night's trunk and at the hub go into one van per area, oldest first while they fit,
//!   each van's route is put in order (stop 1, 2, 3...), and each customer gets a window.
//!   `POST /api/routes/plan[?date=]` plans (or re-plans routes not yet out) on demand.
//! - `POST /api/linehaul/{id}/arrive`: the trailer reaches the hub. Parcels whose postcode is
//!   in one of the areas wait for (or are already on) a route; the rest go to exceptions.
//! - `POST /api/routes/{id}/start`, `POST /api/routes/{id}/stops/{seq}/complete`: the crew
//!   sets off once every parcel for the route is at the hub, then reports each stop delivered
//!   (installed, old one recycled) or failed. A van does one route a day.
//! - `GET /api/tracking/{tracking number or order id}`: where a customer is in the queue.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8101), `DELIVERY_CONFIG` (default
//! `config/delivery.toml`), `SITE_TIMEZONE` (default Europe/London), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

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
    // Routes used to be limited to one active per van; now it's one a day.
    let routes = db.collection::<Route>("routes");
    // (Listing fails on a fresh database, where the collection doesn't exist yet.)
    let existing = routes.list_index_names().await.unwrap_or_default();
    if existing.iter().any(|n| n == "one_active_route_per_van") {
        routes.drop_index("one_active_route_per_van").await?;
    }
    routes
        .create_indexes([
            // A van goes out once a day.
            IndexModel::builder()
                .keys(doc! { "van": 1, "delivery_date": 1 })
                .options(
                    IndexOptions::builder()
                        .name("one_route_per_van_per_day".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "delivery_date": { "$type": "string" } })
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! { "van": 1, "active": 1, "delivery_date": 1 })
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
        plan_at = config.schedule.plan_at,
        first_drop = config.schedule.first_drop,
        "Delivery service started"
    );
    let hub = Hub::new(outbox, config);
    let schedule = hub.clone();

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
                health.serve_with(
                    api::routes(hub),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("trailer-departed consumer", consumer.start(&shutdown)),
            Component::new("route plan schedule", {
                let shutdown = shutdown.clone();
                async move {
                    schedule.run_schedule(&shutdown).await;
                    Ok::<_, BoxError>(())
                }
            }),
        ],
    )
    .await
}
