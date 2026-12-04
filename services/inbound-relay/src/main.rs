//! Relay for the inbound outbox: publishes committed `ItemsReceived` events to Kafka.
//!
//! Runs as its own process so receiving keeps working (events simply queue up in MongoDB) even
//! if Kafka or the relay is down. Running several copies is safe: records are claimed with a
//! lease, so each is published by one relay at a time.
//!
//! Subcommands: `setup` (outbox indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8092), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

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
#[command(about = "Publishes the inbound outbox to Kafka")]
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
    topics::for_service(&[topics::ITEMS_RECEIVED], &[])
}

async fn setup() -> Result<(), BoxError> {
    Outbox::new(common_outbox::connect(DB_NAME).await?)
        .ensure_indexes()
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
    health.watch("mongodb", checks::INTERVAL, &shutdown, checks::mongo(db));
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
                health.serve(port_from_env(HEALTH_PORT), shutdown.clone()),
            ),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
