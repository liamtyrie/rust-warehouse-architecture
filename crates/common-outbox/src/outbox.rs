use std::time::Duration;

use common_events::{DomainEvent, EventEnvelope};
use mongodb::{
    bson::{doc, DateTime},
    error::{ErrorKind, WriteFailure},
    options::{Acknowledgment, IndexOptions, ReadConcern, WriteConcern},
    ClientSession, Collection, Database, IndexModel,
};
use serde::{Deserialize, Serialize};

use crate::{OutboxRecord, OutboxResult, OutboxStatus};

const OUTBOX_COLLECTION: &str = "outbox";
const INBOX_COLLECTION: &str = "processed_events";

/// How long published records are kept before MongoDB's TTL monitor deletes them.
const SENT_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// A record that an incoming event has been handled. `_id` is the incoming `event_id`, so the
/// unique `_id` index is what makes de-duplication race-free.
#[derive(Debug, Serialize, Deserialize)]
struct ProcessedEvent {
    #[serde(rename = "_id")]
    event_id: String,
    event_type: String,
    processed_at: DateTime,
}

/// Backlog figures for dashboards and alerting.
#[derive(Debug, Clone, Serialize)]
pub struct OutboxStats {
    /// Waiting to be published (including records backing off after a failed attempt).
    pub pending: u64,
    /// Claimed by a relay right now.
    pub processing: u64,
    /// Gave up after too many attempts; needs attention.
    pub failed: u64,
    pub sent_last_minute: u64,
    /// Age of the oldest record not yet sent (pending or processing).
    pub oldest_pending_secs: Option<i64>,
}

/// A service's outbox (and inbox) living in the service's own database.
#[derive(Clone)]
pub struct Outbox {
    db: Database,
    outbox: Collection<OutboxRecord>,
    inbox: Collection<ProcessedEvent>,
}

impl Outbox {
    pub fn new(db: Database) -> Self {
        Self {
            outbox: db.collection(OUTBOX_COLLECTION),
            inbox: db.collection(INBOX_COLLECTION),
            db,
        }
    }

    pub fn database(&self) -> &Database {
        &self.db
    }

    pub(crate) fn records(&self) -> &Collection<OutboxRecord> {
        &self.outbox
    }

    /// Current backlog. Cheap: counts use the status index, and `sent_at` is indexed for TTL.
    pub async fn stats(&self) -> OutboxResult<OutboxStats> {
        let count = |status: &'static str| self.outbox.count_documents(doc! { "status": status });
        let now = DateTime::now().timestamp_millis();
        let oldest = self
            .outbox
            .find_one(doc! { "status": { "$in": ["pending", "processing"] } })
            .sort(doc! { "created_at": 1 })
            .await?;
        Ok(OutboxStats {
            pending: count("pending").await?,
            processing: count("processing").await?,
            failed: count("failed").await?,
            sent_last_minute: self
                .outbox
                .count_documents(
                    doc! { "sent_at": { "$gte": DateTime::from_millis(now - 60_000) } },
                )
                .await?,
            oldest_pending_secs: oldest.map(|r| (now - r.created_at.timestamp_millis()) / 1000),
        })
    }

    /// Create the indexes the relay relies on. Safe to call on every start-up.
    pub async fn ensure_indexes(&self) -> OutboxResult<()> {
        self.outbox
            .create_indexes([
                // The relay's "what's next?" query.
                IndexModel::builder()
                    .keys(doc! { "status": 1, "available_at": 1, "created_at": 1 })
                    .build(),
                // Finding claims whose lease has expired.
                IndexModel::builder()
                    .keys(doc! { "status": 1, "claimed_at": 1 })
                    .build(),
                // Keep the outbox small: delete published records after a retention period.
                // Only documents that *have* a `sent_at` date are affected.
                IndexModel::builder()
                    .keys(doc! { "sent_at": 1 })
                    .options(IndexOptions::builder().expire_after(SENT_RETENTION).build())
                    .build(),
            ])
            .await?;
        Ok(())
    }

    /// Start a transaction for writing business state plus outgoing events.
    pub async fn begin(&self) -> OutboxResult<UnitOfWork> {
        let mut session = self.db.client().start_session().await?;
        session
            .start_transaction()
            .read_concern(ReadConcern::snapshot())
            .write_concern(WriteConcern::builder().w(Acknowledgment::Majority).build())
            .await?;

        Ok(UnitOfWork {
            session,
            outbox: self.outbox.clone(),
        })
    }

    /// Start a transaction for handling an incoming event.
    ///
    /// Returns `Ok(None)` if this event has already been processed, in which case the caller
    /// should just acknowledge the message and move on.
    pub async fn begin_for_event<T>(
        &self,
        incoming: &EventEnvelope<T>,
    ) -> OutboxResult<Option<UnitOfWork>> {
        let mut uow = self.begin().await?;

        let marker = ProcessedEvent {
            event_id: incoming.event_id.clone(),
            event_type: incoming.event_type.clone(),
            processed_at: DateTime::now(),
        };

        match self
            .inbox
            .insert_one(marker)
            .session(&mut uow.session)
            .await
        {
            Ok(_) => Ok(Some(uow)),
            Err(e) if is_duplicate_key(&e) => {
                uow.abort().await;
                Ok(None)
            }
            Err(e) => {
                uow.abort().await;
                Err(e.into())
            }
        }
    }
}

/// An open MongoDB transaction. Do your business writes through [`UnitOfWork::session`], add
/// events with [`UnitOfWork::publish`], then [`UnitOfWork::commit`].
///
/// Dropping a `UnitOfWork` without committing aborts the transaction.
pub struct UnitOfWork {
    session: ClientSession,
    outbox: Collection<OutboxRecord>,
}

impl UnitOfWork {
    /// The session to pass to `.session(...)` on every read and write that should be part of
    /// this transaction.
    pub fn session(&mut self) -> &mut ClientSession {
        &mut self.session
    }

    /// Stage an event for publishing. It only becomes visible to the relay once the transaction
    /// commits.
    pub async fn publish<E: DomainEvent>(
        &mut self,
        envelope: &EventEnvelope<E>,
    ) -> OutboxResult<()> {
        let now = DateTime::now();
        let record = OutboxRecord {
            id: envelope.event_id.clone(),
            topic: E::TOPIC.to_string(),
            key: envelope.payload.partition_key(),
            event_type: envelope.event_type.clone(),
            payload: serde_json::to_string(envelope)?,
            status: OutboxStatus::Pending,
            attempts: 0,
            created_at: now,
            available_at: now,
            claimed_at: None,
            claim_token: None,
            sent_at: None,
            last_error: None,
        };

        self.outbox
            .insert_one(record)
            .session(&mut self.session)
            .await?;
        Ok(())
    }

    pub async fn commit(mut self) -> OutboxResult<()> {
        loop {
            match self.session.commit_transaction().await {
                Ok(()) => return Ok(()),
                // The commit may or may not have applied (e.g. a network blip). Committing again
                // is explicitly safe and is what the MongoDB spec recommends.
                Err(e) if e.contains_label(mongodb::error::UNKNOWN_TRANSACTION_COMMIT_RESULT) => {
                    tracing::warn!("Commit result unknown, retrying commit: {e}");
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub async fn abort(mut self) {
        // Errors here just mean the server already aborted it (e.g. after a write error).
        let _ = self.session.abort_transaction().await;
    }
}

/// True if a write failed on a unique index.
pub fn is_duplicate_key(e: &mongodb::error::Error) -> bool {
    const DUPLICATE_KEY: i32 = 11000;
    match e.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(we)) => we.code == DUPLICATE_KEY,
        ErrorKind::Command(ce) => ce.code == DUPLICATE_KEY,
        _ => false,
    }
}
