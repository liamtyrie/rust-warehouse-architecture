use std::{sync::Arc, time::Duration};

use common_kafka::EventProducer;
use futures_util::StreamExt;
use mongodb::{
    bson::{doc, DateTime, Document},
    options::ReturnDocument,
    Collection,
};
use tokio::{sync::Notify, task::JoinHandle, time::interval};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{Outbox, OutboxRecord, OutboxResult};

#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// How long a claim is honoured. Must comfortably exceed a Kafka produce timeout, otherwise
    /// a slow-but-successful publish could be claimed and sent again by another relay.
    pub lease: Duration,
    /// Safety-net poll, in case a change stream event is missed (e.g. during a reconnect).
    pub poll_interval: Duration,
    /// After this many attempts a record is marked `failed` and left alone.
    pub max_attempts: u32,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            lease: Duration::from_secs(30),
            poll_interval: Duration::from_secs(5),
            max_attempts: 10,
            base_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(5 * 60),
        }
    }
}

/// Publishes committed outbox records to Kafka. See the crate docs for the guarantees.
///
/// Delivery is **at least once**: if the process dies after Kafka acknowledges a record but
/// before it is marked `sent`, it will be published again. Consumers must de-duplicate on
/// `event_id` (see [`Outbox::begin_for_event`]).
pub struct OutboxRelay {
    outbox: Outbox,
    producer: EventProducer,
    config: RelayConfig,
    wake: Arc<Notify>,
}

impl OutboxRelay {
    pub fn new(outbox: Outbox, producer: EventProducer, config: RelayConfig) -> Self {
        Self {
            outbox,
            producer,
            config,
            wake: Arc::new(Notify::new()),
        }
    }

    /// Run until `shutdown` is cancelled. The record being published at that moment is
    /// finished, then the relay stops. (Even a hard kill is safe: anything mid-flight is picked
    /// up again once its lease expires; stopping cleanly just avoids waiting for that.)
    pub async fn run(&self, shutdown: &CancellationToken) {
        let _watcher = AbortOnDrop(tokio::spawn(watch_inserts(
            self.outbox.records().clone_with_type::<Document>(),
            self.wake.clone(),
        )));

        let mut poll = interval(self.config.poll_interval);
        tracing::info!(db = self.outbox.database().name(), "Outbox relay started");

        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = poll.tick() => {}
                _ = self.wake.notified() => {}
            }

            if let Err(e) = self.drain(shutdown).await {
                tracing::error!("Outbox relay error, will retry: {e}");
            }
        }
        self.producer.flush(Duration::from_secs(5));
        tracing::info!(db = self.outbox.database().name(), "Outbox relay stopped");
    }

    /// Publish everything that is currently due, stopping early if shutdown is requested.
    pub async fn drain(&self, shutdown: &CancellationToken) -> OutboxResult<usize> {
        let mut published = 0;
        while !shutdown.is_cancelled() {
            let Some(record) = self.claim_next().await? else {
                break;
            };
            if self.publish(record).await? {
                published += 1;
            }
        }
        Ok(published)
    }

    /// Atomically claim the oldest record that is due, or whose previous claim has expired.
    async fn claim_next(&self) -> OutboxResult<Option<OutboxRecord>> {
        let now = DateTime::now();
        let lease_cutoff =
            DateTime::from_millis(now.timestamp_millis() - self.config.lease.as_millis() as i64);
        let token = Uuid::new_v4().to_string();

        let claimed = self
            .outbox
            .records()
            .find_one_and_update(
                doc! { "$or": [
                    { "status": "pending", "available_at": { "$lte": now } },
                    { "status": "processing", "claimed_at": { "$lte": lease_cutoff } },
                ]},
                doc! {
                    "$set": { "status": "processing", "claimed_at": now, "claim_token": token },
                    "$inc": { "attempts": 1 },
                },
            )
            .sort(doc! { "created_at": 1 })
            .return_document(ReturnDocument::After)
            .await?;

        Ok(claimed)
    }

    /// Returns whether the record was published.
    async fn publish(&self, record: OutboxRecord) -> OutboxResult<bool> {
        let token = record.claim_token.clone().unwrap_or_default();
        let claim = doc! { "_id": &record.id, "claim_token": &token };

        let sent = self
            .producer
            .send(
                &record.topic,
                &record.key,
                record.payload.as_bytes(),
                &[("event_id", &record.id), ("event_type", &record.event_type)],
            )
            .await;

        match sent {
            Ok(()) => {
                let result = self
                    .outbox
                    .records()
                    .update_one(
                        claim,
                        doc! {
                            "$set": { "status": "sent", "sent_at": DateTime::now() },
                            "$unset": { "claim_token": "", "claimed_at": "", "last_error": "" },
                        },
                    )
                    .await?;

                if result.matched_count == 0 {
                    // Our lease expired before we finished, so another relay re-claimed it. It
                    // will be (or was) published again; consumers de-duplicate on event_id.
                    tracing::warn!(event_id = record.id, "Lease lost after publishing");
                } else {
                    tracing::info!(
                        event_id = record.id,
                        event_type = record.event_type,
                        topic = record.topic,
                        "Published"
                    );
                }
                Ok(true)
            }
            Err(e) => {
                let give_up = record.attempts >= self.config.max_attempts;
                let backoff = self.backoff(record.attempts);
                let available_at = DateTime::from_millis(
                    DateTime::now().timestamp_millis() + backoff.as_millis() as i64,
                );

                self.outbox
                    .records()
                    .update_one(
                        claim,
                        doc! {
                            "$set": {
                                "status": if give_up { "failed" } else { "pending" },
                                "available_at": available_at,
                                "last_error": e.to_string(),
                            },
                            "$unset": { "claim_token": "", "claimed_at": "" },
                        },
                    )
                    .await?;

                if give_up {
                    tracing::error!(
                        event_id = record.id,
                        attempts = record.attempts,
                        "Giving up on outbox record, marked failed: {e}"
                    );
                } else {
                    tracing::warn!(
                        event_id = record.id,
                        attempts = record.attempts,
                        "Publish failed, retrying in {backoff:?}: {e}"
                    );
                }
                Ok(false)
            }
        }
    }

    fn backoff(&self, attempts: u32) -> Duration {
        let exponent = attempts.saturating_sub(1).min(16);
        self.config
            .base_backoff
            .saturating_mul(1 << exponent)
            .min(self.config.max_backoff)
    }
}

/// Wake the relay whenever a record is inserted. Inserts made inside a transaction only show up
/// here once it commits, which is exactly what we want.
async fn watch_inserts(collection: Collection<Document>, wake: Arc<Notify>) {
    loop {
        match collection
            .watch()
            .pipeline([doc! { "$match": { "operationType": "insert" } }])
            .await
        {
            Ok(mut stream) => {
                while let Some(event) = stream.next().await {
                    match event {
                        Ok(_) => wake.notify_one(),
                        Err(e) => {
                            tracing::warn!("Change stream error, reconnecting: {e}");
                            break;
                        }
                    }
                }
            }
            Err(e) => tracing::warn!("Could not open change stream, relying on polling: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
