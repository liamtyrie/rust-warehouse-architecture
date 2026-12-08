//! Receiving: the inbound dock (trucks at doors, cases unloaded onto the dock, cases received
//! into totes; see [`dock`]) and the relay for its outbox, which publishes `ItemsReceived` (and
//! `ProblemReported` for units damaged on arrival) to Kafka.
//!
//! Receiving keeps working if Kafka is down: events simply queue up in MongoDB. Running several
//! copies is safe: outbox records are claimed with a lease, so each is published by one relay
//! at a time, and every dock change is a conditional update or a transaction.
//!
//! Subcommands: `setup` (outbox, receipt, truck and case indexes, topics; run once as a Job) and
//! `run` (the default).
//! Environment: `HEALTH_PORT` (default 8092), `INBOUND_DOORS` (default 4), `MONGODB_URI`,
//! `KAFKA_BROKERS`, `LOG_FORMAT`.

mod api;
mod dock;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_kafka::{EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};

const DB_NAME: &str = "warehouse_inbound";
const HEALTH_PORT: u16 = 8092;

#[derive(Parser)]
#[command(about = "Receiving: the inbound dock, and the relay for its outbox")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create outbox indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Relay events until shut down (the default).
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

fn produces() -> Vec<TopicSpec> {
    topics::for_service(&[topics::ITEMS_RECEIVED, topics::PROBLEM_REPORTED], &[])
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    // Recent receipts, for the dashboard.
    db.collection::<mongodb::bson::Document>("receipts")
        .create_index(
            mongodb::IndexModel::builder()
                .keys(mongodb::bson::doc! { "received_at": -1 })
                .build(),
        )
        .await?;
    db.collection::<dock::Truck>("trucks")
        .create_indexes(dock::truck_indexes())
        .await?;
    db.collection::<dock::Case>("cases")
        .create_indexes(dock::case_indexes())
        .await?;
    TopicAdmin::new(&KafkaConfig::from_env())?
        .ensure_topics(&produces())
        .await?;
    tracing::info!("Setup complete");
    Ok(())
}

async fn run() -> Result<(), BoxError> {
    let shutdown = shutdown_token();
    let db = common_outbox::connect(DB_NAME).await?;
    let kafka = KafkaConfig::from_env();
    let relay = OutboxRelay::new(
        Outbox::new(db.clone()),
        EventProducer::new(&kafka)?,
        RelayConfig::default(),
    );

    let health = Health::new("inbound-relay");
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
        checks::kafka(&kafka, produces().into_iter().map(|t| t.name).collect())?,
    );
    health.mark_started();

    run_components(
        &shutdown,
        vec![
            Component::new(
                "health",
                health.serve_with(
                    api::routes(db.clone()).merge(dock::routes(dock::Dock::new(
                        Outbox::new(db),
                        env_or("INBOUND_DOORS", 4),
                    ))),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}

fn env_or(name: &str, default: u32) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
