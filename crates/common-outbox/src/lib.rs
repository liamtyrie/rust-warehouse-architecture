//! A reusable implementation of the Transactional Outbox pattern on MongoDB.
//!
//! ## Writing side ([`Outbox`] / [`UnitOfWork`])
//!
//! A service never publishes to Kafka directly. Instead it opens a [`UnitOfWork`] (a MongoDB
//! multi-document transaction), writes its own business documents *and* the events describing
//! them, then commits. Either both are stored or neither is, so state and events can never
//! disagree.
//!
//! When reacting to an event from another service, [`Outbox::begin_for_event`] also records the
//! incoming `event_id` inside the same transaction (an "inbox"). Kafka delivers at least once, so
//! the same event may arrive twice; the second delivery is detected and skipped.
//!
//! ## Publishing side ([`OutboxRelay`])
//!
//! A relay drains the outbox collection to Kafka. It is woken instantly by a change stream and
//! also polls on an interval as a safety net. Records are claimed with a time-limited lease, so a
//! relay that crashes mid-publish does not strand records: once the lease expires another relay
//! (or the same one after restart) picks them up again. Failed publishes back off exponentially
//! and are retried until they go: an event is never dropped. Events for the same topic and key
//! are published in the order they were written, even with several relays running.

mod error;
mod outbox;
mod record;
mod relay;

pub use error::{OutboxError, OutboxResult};
pub use outbox::{is_duplicate_key, Outbox, OutboxStats, UnitOfWork, STUCK_AFTER_ATTEMPTS};
pub use record::{OutboxRecord, OutboxStatus};
pub use relay::{OutboxRelay, RelayConfig};

/// Connect to MongoDB using `MONGODB_URI` and return the
/// named database. Each service owns its own database.
///
/// The default connects straight to the docker-compose primary. The replica set advertises its
/// members as `host.docker.internal`, which does not resolve on a macOS host, so normal replica
/// set discovery would fail outside Docker.
pub async fn connect(db_name: &str) -> mongodb::error::Result<mongodb::Database> {
    let uri = std::env::var("MONGODB_URI")
        .unwrap_or_else(|_| "mongodb://localhost:27017/?directConnection=true".into());
    let client = mongodb::Client::with_uri_str(uri).await?;
    Ok(client.database(db_name))
}
