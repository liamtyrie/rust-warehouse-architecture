use crate::config::KafkaConfig;
use crate::error::{KafkaError, KafkaResult};
use crate::producer::EventProducer;
use async_trait::async_trait;
use futures::StreamExt;
use rdkafka::client::ClientContext;
use rdkafka::consumer::{
    BaseConsumer, CommitMode, Consumer, ConsumerContext, Rebalance, StreamConsumer,
};
use rdkafka::message::{BorrowedMessage, Headers, Message};
use rdkafka::ClientConfig;
use rdkafka::{Offset, TopicPartitionList};
use std::collections::HashMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Headers added to a message when it is dead-lettered. The original message's own headers are
/// kept alongside them, so a replay can restore it exactly.
pub mod dlq_headers {
    pub const PREFIX: &str = "dlq.";
    pub const ORIGINAL_TOPIC: &str = "dlq.original_topic";
    pub const ORIGINAL_PARTITION: &str = "dlq.original_partition";
    pub const ORIGINAL_OFFSET: &str = "dlq.original_offset";
    pub const CONSUMER_GROUP: &str = "dlq.consumer_group";
    pub const ERROR: &str = "dlq.error";
    pub const FAILED_AT: &str = "dlq.failed_at";
    /// Set on a message that was put back onto its original topic by `warehouse-ops dlq replay`.
    pub const REPLAYED_FROM: &str = "dlq.replayed_from";
}

/// Logs partition assignments, so it's visible how work is split between instances.
struct LoggingContext {
    group_id: String,
}

impl ClientContext for LoggingContext {}

impl ConsumerContext for LoggingContext {
    /// With cooperative rebalancing the callback only receives the *change* (partitions gained
    /// or lost), so log the consumer's full assignment afterwards instead.
    fn post_rebalance(&self, consumer: &BaseConsumer<Self>, rebalance: &Rebalance<'_>) {
        let change = match rebalance {
            Rebalance::Assign(p) => format!("+{}", p.count()),
            Rebalance::Revoke(p) => format!("-{}", p.count()),
            Rebalance::Error(e) => {
                tracing::warn!(group = self.group_id, "Rebalance error: {e}");
                return;
            }
        };
        let mut owned: Vec<i32> = consumer
            .assignment()
            .map(|a| a.elements().iter().map(|p| p.partition()).collect())
            .unwrap_or_default();
        owned.sort_unstable();
        tracing::info!(
            group = self.group_id,
            change,
            partitions = ?owned,
            "Partition assignment"
        );
    }
}

enum Outcome {
    Handled,
    GaveUp(KafkaError),
    /// Shutdown arrived while waiting to retry.
    Interrupted,
}

#[async_trait]
pub trait MessageHandler: Send + Sync {
    async fn handle(&self, key: &[u8], payload: &[u8]) -> KafkaResult<()>;
}

/// Consumes a single topic with at-least-once semantics.
///
/// Offsets are committed only after the handler succeeds. If the handler keeps failing, the
/// message is published to `<topic>.dlq` and *then* committed, so a poison message never blocks
/// the partition and is never silently lost.
///
/// ## Shutdown
///
/// When the shutdown token is cancelled the consumer stops taking new messages, lets the message
/// in hand finish (a handler call is never cut off half-way), synchronously commits what it has
/// processed, and leaves the group so its partitions are reassigned straight away instead of
/// after a session timeout. A message that is mid-retry is abandoned *uncommitted*, so another
/// instance picks it up; handlers are idempotent, so that's safe.
pub struct EventConsumer {
    consumer: StreamConsumer<LoggingContext>,
    group_id: String,
    handler: Box<dyn MessageHandler>,
    dead_letter: EventProducer,
    dead_letter_topic: String,
    max_retries: u32,
}

impl EventConsumer {
    /// `dead_letter` is the producer used to park failed messages. Pass a clone of the service's
    /// one producer: clones share a single connection.
    pub fn new(
        config: &KafkaConfig,
        topic: &str,
        group_id: &str,
        handler: Box<dyn MessageHandler>,
        dead_letter: EventProducer,
    ) -> KafkaResult<Self> {
        let consumer: StreamConsumer<LoggingContext> = ClientConfig::new()
            .set("bootstrap.servers", &config.brokers)
            .set("group.id", group_id)
            .set("enable.auto.commit", "false")
            .set("auto.offset.reset", "earliest")
            .set("session.timeout.ms", "6000")
            .set("max.poll.interval.ms", "300000")
            // Incremental rebalancing: when an instance joins or leaves, only the partitions
            // that move are paused, instead of every consumer stopping everything.
            .set("partition.assignment.strategy", "cooperative-sticky")
            .create_with_context(LoggingContext {
                group_id: group_id.to_string(),
            })
            .map_err(|e| KafkaError::ClientCreation(e.to_string()))?;

        consumer
            .subscribe(&[topic])
            .map_err(|e| KafkaError::ClientCreation(e.to_string()))?;

        Ok(EventConsumer {
            consumer,
            group_id: group_id.to_string(),
            handler,
            dead_letter,
            dead_letter_topic: common_events::topics::dead_letter(topic),
            max_retries: config.max_retries,
        })
    }

    /// Consume until `shutdown` is cancelled (or a fatal error occurs).
    pub async fn start(&self, shutdown: &CancellationToken) -> KafkaResult<()> {
        let mut message_stream = self.consumer.stream();
        // Next offset to resume from, per partition, for everything fully handled.
        let mut processed: HashMap<(String, i32), i64> = HashMap::new();

        loop {
            let message_result = tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                next = message_stream.next() => match next {
                    Some(result) => result,
                    None => break,
                },
            };
            let message = match message_result {
                Ok(message) => message,
                Err(e) => {
                    tracing::error!("Error receiving message: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };

            let key = message.key().unwrap_or_default();
            let payload = message.payload().unwrap_or_default();

            match self.process_with_retry(key, payload, shutdown).await {
                Outcome::Handled => {}
                Outcome::Interrupted => {
                    tracing::info!(
                        topic = message.topic(),
                        partition = message.partition(),
                        offset = message.offset(),
                        "Shutting down mid-retry; leaving message uncommitted for redelivery"
                    );
                    break;
                }
                Outcome::GaveUp(err) => {
                    tracing::error!(
                        topic = message.topic(),
                        partition = message.partition(),
                        offset = message.offset(),
                        "Giving up on message, sending to {}: {err}",
                        self.dead_letter_topic
                    );
                    // If the DLQ itself is unreachable, bail out *without* committing so the
                    // message is redelivered after restart rather than lost.
                    self.send_to_dead_letter(&message, &err).await?;
                }
            }

            self.consumer
                .commit_message(&message, CommitMode::Async)
                .map_err(|e| KafkaError::MessageDelivery(e.to_string()))?;
            processed.insert(
                (message.topic().to_string(), message.partition()),
                message.offset() + 1,
            );
        }

        self.close(&processed);
        Ok(())
    }

    /// Make sure the last commits have landed, then leave the group.
    fn close(&self, processed: &HashMap<(String, i32), i64>) {
        if !processed.is_empty() {
            let mut offsets = TopicPartitionList::new();
            for ((topic, partition), offset) in processed {
                let _ = offsets.add_partition_offset(topic, *partition, Offset::Offset(*offset));
            }
            // Only commit for partitions we still own; after a rebalance the new owner's
            // position wins.
            if let Ok(assigned) = self.consumer.assignment() {
                let owned: Vec<(String, i32)> = assigned
                    .elements()
                    .iter()
                    .map(|e| (e.topic().to_string(), e.partition()))
                    .collect();
                let mut ours = TopicPartitionList::new();
                for e in offsets.elements() {
                    if owned.contains(&(e.topic().to_string(), e.partition())) {
                        let _ = ours.add_partition_offset(e.topic(), e.partition(), e.offset());
                    }
                }
                if ours.count() > 0 {
                    if let Err(e) = self.consumer.commit(&ours, CommitMode::Sync) {
                        tracing::warn!(group = self.group_id, "Final commit failed: {e}");
                    }
                }
            }
        }
        self.consumer.unsubscribe();
        tracing::info!(group = self.group_id, "Consumer stopped and left the group");
    }

    async fn process_with_retry(
        &self,
        key: &[u8],
        payload: &[u8],
        shutdown: &CancellationToken,
    ) -> Outcome {
        let mut attempt = 0;
        let mut backoff = Duration::from_millis(100);

        loop {
            match self.handler.handle(key, payload).await {
                Ok(()) => return Outcome::Handled,
                Err(e) if !e.is_retryable() => return Outcome::GaveUp(e),
                Err(e) if attempt + 1 >= self.max_retries => return Outcome::GaveUp(e),
                Err(e) => {
                    attempt += 1;
                    tracing::warn!("Attempt {attempt} failed, retrying in {backoff:?}: {e}");
                    tokio::select! {
                        _ = shutdown.cancelled() => return Outcome::Interrupted,
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    async fn send_to_dead_letter(
        &self,
        message: &BorrowedMessage<'_>,
        err: &KafkaError,
    ) -> KafkaResult<()> {
        let key = String::from_utf8_lossy(message.key().unwrap_or_default()).into_owned();

        // Keep the original headers (event_id, event_type...) so a replay is faithful, and keep
        // the replay marker so a message that fails again shows where it was replayed from.
        // Other dlq.* headers are dropped: they're about to be rewritten for this failure.
        let mut headers: Vec<(String, String)> = message
            .headers()
            .map(|h| {
                h.iter()
                    .filter(|h| {
                        h.key == dlq_headers::REPLAYED_FROM
                            || !h.key.starts_with(dlq_headers::PREFIX)
                    })
                    .map(|h| {
                        let value = String::from_utf8_lossy(h.value.unwrap_or_default());
                        (h.key.to_string(), value.into_owned())
                    })
                    .collect()
            })
            .unwrap_or_default();
        headers.extend([
            (dlq_headers::ORIGINAL_TOPIC.into(), message.topic().into()),
            (
                dlq_headers::ORIGINAL_PARTITION.into(),
                message.partition().to_string(),
            ),
            (
                dlq_headers::ORIGINAL_OFFSET.into(),
                message.offset().to_string(),
            ),
            (dlq_headers::CONSUMER_GROUP.into(), self.group_id.clone()),
            (dlq_headers::ERROR.into(), err.to_string()),
            (
                dlq_headers::FAILED_AT.into(),
                chrono::Utc::now().to_rfc3339(),
            ),
        ]);
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        self.dead_letter
            .send(
                &self.dead_letter_topic,
                &key,
                message.payload().unwrap_or_default(),
                &headers,
            )
            .await
    }
}
