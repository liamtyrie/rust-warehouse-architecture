//! The shared event contract between warehouse services.
//!
//! Every message on Kafka is an [`EventEnvelope`] serialised as JSON. The envelope carries the
//! metadata every consumer needs (a unique `event_id` for de-duplication, the `event_type`, and
//! correlation/causation ids so a single item can be traced from the dock door to the shelf),
//! while `payload` carries the domain-specific body.
//!
//! Each domain event implements [`DomainEvent`], which ties the payload type to its topic and to
//! the key used for Kafka partitioning (and therefore ordering).

use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

pub mod catalog;
pub mod icqa;
pub mod inbound;
pub mod inventory;
pub mod orders;
pub mod packing;
pub mod picking;
pub mod problem_solve;
pub mod shipping;
mod sku;
pub mod stow;

pub use sku::{InvalidSku, Sku};

pub mod topics;

/// A domain event that can be published through an outbox.
pub trait DomainEvent: Serialize + DeserializeOwned + Send + Sync {
    /// Stable name of the event, e.g. `"ItemsReceived"`.
    const EVENT_TYPE: &'static str;
    /// Bump when the payload shape changes in a breaking way.
    const EVENT_VERSION: u16 = 1;
    /// The topic this event is published to.
    const TOPIC: &'static str;

    /// The id of the thing this event is about (a receipt, a stow, an order...).
    fn aggregate_id(&self) -> String;

    /// Kafka message key. Events with the same key land on the same partition and are therefore
    /// consumed in order.
    fn partition_key(&self) -> String;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope<T> {
    /// Globally unique id. Consumers use this to ignore duplicate deliveries.
    pub event_id: String,
    pub event_type: String,
    pub event_version: u16,
    pub aggregate_id: String,
    pub occurred_at: DateTime<Utc>,
    /// Shared by every event in the same end-to-end flow (e.g. one item's journey).
    pub correlation_id: String,
    /// The `event_id` of the event that caused this one, if any.
    pub causation_id: Option<String>,
    pub payload: T,
}

impl<T: DomainEvent> EventEnvelope<T> {
    /// Wrap a payload that starts a new flow (e.g. an item scanned at the dock).
    pub fn new(payload: T) -> Self {
        let event_id = Uuid::new_v4().to_string();
        Self {
            correlation_id: event_id.clone(),
            event_id,
            event_type: T::EVENT_TYPE.to_string(),
            event_version: T::EVENT_VERSION,
            aggregate_id: payload.aggregate_id(),
            occurred_at: Utc::now(),
            causation_id: None,
            payload,
        }
    }

    /// Wrap a payload produced in reaction to `cause`, carrying the correlation id forward.
    pub fn caused_by<C>(payload: T, cause: &EventEnvelope<C>) -> Self {
        let mut envelope = Self::new(payload);
        envelope.correlation_id = cause.correlation_id.clone();
        envelope.causation_id = Some(cause.event_id.clone());
        envelope
    }
}
