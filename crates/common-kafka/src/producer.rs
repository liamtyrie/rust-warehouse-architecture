use crate::config::KafkaConfig;
use crate::error::{KafkaError, KafkaResult};
use rdkafka::config::ClientConfig;
use rdkafka::message::{Header, OwnedHeaders};
use rdkafka::producer::{FutureProducer, FutureRecord, Producer};
use std::time::Duration;

#[derive(Clone)]
pub struct EventProducer {
    producer: FutureProducer,
    timeout: Duration,
}

impl EventProducer {
    pub fn new(config: &KafkaConfig) -> KafkaResult<Self> {
        let producer: FutureProducer = ClientConfig::new()
            .set("bootstrap.servers", &config.brokers)
            .set("message.timeout.ms", config.timeout_ms.to_string())
            // Idempotence stops broker-side retries from writing duplicates or reordering
            // messages within a partition.
            .set("enable.idempotence", "true")
            .set("acks", "all")
            .set("compression.type", "lz4")
            .set("retry.backoff.ms", "500")
            .set("queue.buffering.max.messages", "100000")
            .set("queue.buffering.max.kbytes", "1048576")
            .set("batch.size", "16384")
            .set("linger.ms", "5")
            .create()
            .map_err(|e| KafkaError::ClientCreation(e.to_string()))?;

        Ok(EventProducer {
            producer,
            timeout: Duration::from_millis(config.timeout_ms),
        })
    }

    /// Send a message and wait for the broker to acknowledge it.
    pub async fn send(
        &self,
        topic: &str,
        key: &str,
        payload: &[u8],
        headers: &[(&str, &str)],
    ) -> KafkaResult<()> {
        let mut owned_headers = OwnedHeaders::new_with_capacity(headers.len());
        for (name, value) in headers {
            owned_headers = owned_headers.insert(Header {
                key: name,
                value: Some(*value),
            });
        }

        let record = FutureRecord::to(topic)
            .payload(payload)
            .key(key)
            .headers(owned_headers);

        self.producer
            .send(record, self.timeout)
            .await
            .map_err(|(err, _)| KafkaError::MessageSend(err.to_string()))?;

        Ok(())
    }

    /// Wait for any queued messages to be delivered. Call during shutdown.
    pub fn flush(&self, timeout: Duration) {
        if let Err(e) = self.producer.flush(timeout) {
            tracing::warn!("Producer flush incomplete: {e}");
        }
    }
}
