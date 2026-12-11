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
use rdkafka::types::RDKafkaErrorCode;
use rdkafka::ClientConfig;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Receive errors are logged at most this often while they last.
const ERROR_LOG_EVERY: Duration = Duration::from_secs(10);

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
/// A message's offset is stored only after the handler succeeds. If the handler keeps failing,
/// the message is published to `<topic>.dlq` and *then* stored, so a poison message never blocks
/// the partition and is never silently lost.
///
/// librdkafka commits the stored offsets every second, before giving up partitions in a
/// rebalance, and on shutdown. A commit that fails (e.g. it races a rebalance) is simply retried
/// on the next round. Committing each message once by hand would lose that commit for good:
/// the partition would show lag forever, and lag-based autoscaling would never scale down.
///
/// ## Shutdown
///
/// When the shutdown token is cancelled the consumer stops taking new messages, lets the message
/// in hand finish (a handler call is never cut off half-way), synchronously commits the stored
/// offsets, and leaves the group so its partitions are reassigned straight away instead of
/// after a session timeout. A message that is mid-retry is abandoned *uncommitted*, so another
/// instance picks it up; handlers are idempotent, so that's safe.
pub struct EventConsumer {
    consumer: StreamConsumer<LoggingContext>,
    group_id: String,
    handler: Box<dyn MessageHandler>,
    dead_letter: EventProducer,
    dead_letter_topic: String,
    retry_for: Duration,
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
            // At-least-once: offsets are stored by hand after processing (never on receipt),
            // and committed by librdkafka in the background.
            .set("enable.auto.commit", "true")
            .set("enable.auto.offset.store", "false")
            .set("auto.commit.interval.ms", "1000")
            .set("auto.offset.reset", "earliest")
            .set("session.timeout.ms", "6000")
            // Retrying a message (up to `retry_for`) happens between polls; allow for that plus
            // a margin, or the broker would decide this consumer had died mid-retry.
            .set(
                "max.poll.interval.ms",
                (config.retry_for + Duration::from_secs(120))
                    .as_millis()
                    .to_string(),
            )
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
            retry_for: config.retry_for,
        })
    }

    /// Consume until `shutdown` is cancelled (or a fatal error occurs).
    pub async fn start(&self, shutdown: &CancellationToken) -> KafkaResult<()> {
        let mut message_stream = self.consumer.stream();
        // Receive errors (the broker unreachable, say) are reported by librdkafka, which
        // reconnects by itself. During an outage it queues thousands of them ahead of the
        // messages, so they're only summarised in the log, and passed over quickly: a long pause
        // for each would leave the consumer hours behind once the broker is back.
        let mut errors = 0_u64;
        let mut last_logged: Option<tokio::time::Instant> = None;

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
                    errors += 1;
                    if last_logged.is_none_or(|at| at.elapsed() >= ERROR_LOG_EVERY) {
                        tracing::error!(
                            errors,
                            "Error receiving messages (errors since last report): {e}"
                        );
                        errors = 0;
                        last_logged = Some(tokio::time::Instant::now());
                    }
                    // Just enough not to spin if the client fails every call.
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                }
            };
            if last_logged.take().is_some() {
                tracing::info!(unlogged_errors = errors, "Receiving messages again");
                errors = 0;
            }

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

            // Fails only if the partition was reassigned while we were handling the message;
            // the new owner will process it again, which idempotent handlers make safe.
            if let Err(e) = self.consumer.store_offset_from_message(&message) {
                tracing::debug!(
                    partition = message.partition(),
                    offset = message.offset(),
                    "Offset not stored (partition reassigned?): {e}"
                );
            }
        }

        self.close();
        Ok(())
    }

    /// Make sure the last stored offsets are committed, then leave the group.
    fn close(&self) {
        match self.consumer.commit_consumer_state(CommitMode::Sync) {
            Ok(())
            | Err(rdkafka::error::KafkaError::ConsumerCommit(RDKafkaErrorCode::NoOffset)) => {}
            Err(e) => tracing::warn!(group = self.group_id, "Final commit failed: {e}"),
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
        let started = tokio::time::Instant::now();

        loop {
            match self.handler.handle(key, payload).await {
                Ok(()) => return Outcome::Handled,
                Err(e) if !e.is_retryable() => return Outcome::GaveUp(e),
                Err(e) if started.elapsed() + backoff > self.retry_for => {
                    return Outcome::GaveUp(e)
                }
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
