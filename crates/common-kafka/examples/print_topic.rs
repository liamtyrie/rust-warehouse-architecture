//! Debug helper: print every message on a topic.
//!
//! cargo run -p common-kafka --example print_topic -- inbound.items-received

use async_trait::async_trait;
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, KafkaResult, MessageHandler};

struct MessagePrinter;

#[async_trait]
impl MessageHandler for MessagePrinter {
    async fn handle(&self, key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        println!("Key: {}", String::from_utf8_lossy(key));
        println!("Payload: {}\n", String::from_utf8_lossy(payload));
        Ok(())
    }
}

#[tokio::main]
async fn main() -> KafkaResult<()> {
    tracing_subscriber::fmt::init();

    let topic = std::env::args()
        .nth(1)
        .unwrap_or_else(|| common_events::topics::ITEMS_RECEIVED.to_string());
    // A unique group id so this never steals messages from a real service's consumer group.
    let group_id = format!("print-topic-{}", std::process::id());

    let config = KafkaConfig::from_env();
    let consumer = EventConsumer::new(
        &config,
        &topic,
        &group_id,
        Box::new(MessagePrinter),
        EventProducer::new(&config)?,
    )?;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        stop.cancel();
    });
    consumer.start(&shutdown).await
}
