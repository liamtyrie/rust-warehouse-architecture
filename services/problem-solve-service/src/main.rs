//! Problem Solve: stock that can't carry on through the normal flow (damaged on arrival, nowhere
//! to put it) is brought here, and a person decides what happens to it.
//!
//! - Consumes `ProblemReported` (from receive and stow) and opens a case for each.
//! - Serves the case queue over HTTP, and resolving a case (`POST /api/cases/{id}/resolve`)
//!   publishes `ProblemResolved` through the outbox. A "restow" resolution sends the units back
//!   to stow; the others (return to vendor, liquidate, donate, dispose) mean they leave the
//!   building.
//!
//! Subcommands: `setup` (indexes, topics; run once as a Job) and `run` (the default).
//! Environment: `HEALTH_PORT` (default 8095), `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`.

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
use handler::CaseIntake;
use model::Case;
use mongodb::{bson::doc, IndexModel};

const DB_NAME: &str = "warehouse_problem_solve";
const CONSUMER_GROUP: &str = "problem-solve-service";
const HEALTH_PORT: u16 = 8095;

#[derive(Parser)]
#[command(about = "Problem Solve: cases for stock that can't go through the normal flow")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run`.
    Setup,
    /// Take in problems and serve the case queue until shut down (the default).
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
    topics::for_service(&[topics::PROBLEM_RESOLVED], &[topics::PROBLEM_REPORTED])
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db.clone()).ensure_indexes().await?;
    db.collection::<Case>("cases")
        .create_indexes([
            // The open queue, oldest first.
            IndexModel::builder()
                .keys(doc! { "status": 1, "reported_at": 1 })
                .build(),
            // Resolution history, most recent first.
            IndexModel::builder()
                .keys(doc! { "status": 1, "resolved_at": -1 })
                .build(),
            IndexModel::builder().keys(doc! { "sku": 1 }).build(),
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
    let consumer = EventConsumer::new(
        &kafka,
        topics::PROBLEM_REPORTED,
        CONSUMER_GROUP,
        Box::new(CaseIntake::new(outbox.clone())),
        producer,
    )?;

    let health = Health::new("problem-solve-service");
    health.watch("mongodb", checks::INTERVAL, &shutdown, checks::mongo(db));
    health.watch(
        "kafka",
        checks::INTERVAL,
        &shutdown,
        checks::kafka(&kafka, topics().into_iter().map(|t| t.name).collect())?,
    );
    health.mark_started();
    tracing::info!(topic = topics::PROBLEM_REPORTED, "Problem Solve started");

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
            Component::new("problem-reported consumer", consumer.start(&shutdown)),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}
