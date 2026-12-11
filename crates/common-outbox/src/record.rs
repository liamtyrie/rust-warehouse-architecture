use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboxStatus {
    /// Waiting to be published (possibly backing off after a failed attempt).
    Pending,
    /// Claimed by a relay. If the lease expires the record is treated as pending again.
    Processing,
    /// Acknowledged by Kafka.
    Sent,
    /// Left over from older versions, which gave up after too many attempts. The relay no
    /// longer gives up (an event is never dropped), and puts these back to pending on start.
    Failed,
}

/// One event waiting to be (or already) published.
///
/// Times are stored as BSON dates rather than chrono strings so they can be compared and
/// indexed correctly in queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxRecord {
    /// The event's `event_id`, so the same event can never be inserted twice.
    #[serde(rename = "_id")]
    pub id: String,
    pub topic: String,
    pub key: String,
    pub event_type: String,
    /// The full serialised `EventEnvelope`, exactly as it will be put on the wire.
    pub payload: String,
    pub status: OutboxStatus,
    pub attempts: u32,
    pub created_at: DateTime,
    /// Breaks ties between records created in the same millisecond, in the order they were
    /// written (microseconds since the epoch, strictly increasing within a process).
    #[serde(default)]
    pub seq: i64,
    /// Earliest time the record may be (re)tried. Used for retry back-off.
    pub available_at: DateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<DateTime>,
    /// Random token written when a relay claims the record. Completing or releasing the claim
    /// is conditional on the token, so a relay whose lease expired cannot clobber a newer claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<DateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}
