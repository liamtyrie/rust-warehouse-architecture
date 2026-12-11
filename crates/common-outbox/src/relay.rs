use std::{collections::HashSet, sync::Arc, time::Duration};

use common_kafka::EventProducer;
use futures_util::{StreamExt, TryStreamExt};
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
    /// After this many attempts each further failure is logged as an error. The record is
    /// never given up on: it keeps retrying at the longest back-off.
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
/// Records for the same topic and key are published in the order they were written, one at a
/// time, however many relays are running: a record is only claimed once every earlier record
/// for its key has been sent. A record that can't be published holds back the later ones for
/// its key (and only its key) until it goes.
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

        // Older versions gave up on records and marked them failed; nothing is given up on now.
        match self
            .outbox
            .records()
            .update_many(
                doc! { "status": "failed" },
                doc! { "$set": { "status": "pending", "available_at": DateTime::now() } },
            )
            .await
        {
            Ok(r) if r.modified_count > 0 => tracing::warn!(
                records = r.modified_count,
                "Retrying outbox records an older relay had given up on"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!("Couldn't requeue failed outbox records: {e}"),
        }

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
    ///
    /// A failed publish ends the round: it usually means Kafka is unreachable, and carrying on
    /// would spend an attempt on every waiting record for nothing. The next poll (or insert)
    /// starts another round, in which the failed record is backing off and the others go.
    pub async fn drain(&self, shutdown: &CancellationToken) -> OutboxResult<usize> {
        let mut published = 0;
        while !shutdown.is_cancelled() {
            let Some(record) = self.claim_next().await? else {
                break;
            };
            if !self.publish(record).await? {
                break;
            }
            published += 1;
        }
        Ok(published)
    }

    /// Atomically claim the oldest record that is due (or whose previous claim has expired) and
    /// has nothing older for its key still unsent.
    async fn claim_next(&self) -> OutboxResult<Option<OutboxRecord>> {
        /// Candidates read per page while looking past records held back by an earlier one.
        const PAGE: i64 = 200;
        const MAX_PAGES: usize = 10;

        let now = DateTime::now();
        let lease_cutoff =
            DateTime::from_millis(now.timestamp_millis() - self.config.lease.as_millis() as i64);
        let due = doc! { "$or": [
            { "status": "pending", "available_at": { "$lte": now } },
            { "status": "processing", "claimed_at": { "$lte": lease_cutoff } },
        ]};
        let records = self.outbox.records();
        let mut held_back: HashSet<(String, String)> = HashSet::new();
        let mut after: Option<(DateTime, i64)> = None;

        for _ in 0..MAX_PAGES {
            let mut filter = due.clone();
            if let Some((created, seq)) = after {
                filter = doc! { "$and": [filter, { "$or": [
                    { "created_at": { "$gt": created } },
                    { "created_at": created, "seq": { "$gt": seq } },
                ]}]};
            }
            let page: Vec<OutboxRecord> = records
                .find(filter)
                .sort(doc! { "created_at": 1, "seq": 1 })
                .limit(PAGE)
                .await?
                .try_collect()
                .await?;
            let Some(last) = page.last() else {
                return Ok(None);
            };
            after = Some((last.created_at, last.seq));
            let full = page.len() as i64 == PAGE;

            for candidate in page {
                let key = (candidate.topic.clone(), candidate.key.clone());
                if held_back.contains(&key) {
                    continue;
                }
                let earlier = records
                    .find_one(doc! {
                        "topic": &candidate.topic,
                        "key": &candidate.key,
                        "status": { "$ne": "sent" },
                        "_id": { "$ne": &candidate.id },
                        "$or": [
                            { "created_at": { "$lt": candidate.created_at } },
                            { "created_at": candidate.created_at, "seq": { "$lt": candidate.seq } },
                        ],
                    })
                    .projection(doc! { "_id": 1 })
                    .await?;
                if earlier.is_some() {
                    held_back.insert(key);
                    continue;
                }
                let token = Uuid::new_v4().to_string();
                let mut claim = due.clone();
                claim.insert("_id", &candidate.id);
                if let Some(record) = records
                    .find_one_and_update(
                        claim,
                        doc! {
                            "$set": { "status": "processing", "claimed_at": now, "claim_token": token },
                            "$inc": { "attempts": 1 },
                        },
                    )
                    .return_document(ReturnDocument::After)
                    .await?
                {
                    return Ok(Some(record));
                }
                // Another relay claimed it first; its key is busy now.
                held_back.insert(key);
            }
            if !full {
                break;
            }
        }
        Ok(None)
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
                let stuck = record.attempts >= self.config.max_attempts;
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
                                "status": "pending",
                                "available_at": available_at,
                                "last_error": e.to_string(),
                            },
                            "$unset": { "claim_token": "", "claimed_at": "" },
                        },
                    )
                    .await?;

                if stuck {
                    tracing::error!(
                        event_id = record.id,
                        attempts = record.attempts,
                        "Still can't publish outbox record, retrying in {backoff:?}: {e}"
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
