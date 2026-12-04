//! Relay for the inbound service's outbox: publishes committed `ItemsReceived` events to Kafka.
//!
//! Runs as its own process so receiving keeps working (events simply queue up in MongoDB) even
//! if Kafka or the relay is down. Running several copies is safe: records are claimed with a
//! lease, so each is published by one relay at a time.

use common_events::topics;
use common_kafka::{EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let outbox = Outbox::new(common_outbox::connect("warehouse_inbound").await?);
    outbox.ensure_indexes().await?;

    let kafka = KafkaConfig::from_env();
    TopicAdmin::new(&kafka)?
        .ensure_topics(&topics::for_service(&[topics::ITEMS_RECEIVED], &[]))
        .await?;
    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox, producer, RelayConfig::default());

    tokio::select! {
        _ = relay.run() => {}
        _ = tokio::signal::ctrl_c() => tracing::info!("Shutting down"),
    }
    Ok(())
}
