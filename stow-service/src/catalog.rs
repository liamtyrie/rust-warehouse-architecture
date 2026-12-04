//! Stow's local copy of the product catalog.
//!
//! Stow needs each product's size, weight and handling class to choose a bin. Rather than call
//! the catalog service on every stow (coupling the two and making stow fail whenever the catalog
//! is down), it keeps its own copy, updated from `ProductDetailsChanged` events.

use async_trait::async_trait;
use common_error::error::{KafkaError, KafkaResult};
use common_events::{catalog::ProductDetailsChanged, DomainEvent, EventEnvelope};
use common_kafka::MessageHandler;
use mongodb::{bson::doc, error::ErrorKind, error::WriteFailure, Collection};

use crate::model::ProductReplica;

pub struct ProductReplicaHandler {
    products: Collection<ProductReplica>,
}

impl ProductReplicaHandler {
    pub fn new(products: Collection<ProductReplica>) -> Self {
        Self { products }
    }
}

#[async_trait]
impl MessageHandler for ProductReplicaHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ProductDetailsChanged> = serde_json::from_slice(payload)?;
        if incoming.event_type != ProductDetailsChanged::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }

        let product = ProductReplica::from(incoming.payload);
        let (sku, version) = (product.sku, product.version);

        // Only replace an *older* copy. If we already hold this version or newer, the filter
        // doesn't match, the upsert tries to insert a second document with the same _id, and
        // the duplicate-key error tells us the event is stale. No inbox needed: versioning alone
        // makes this idempotent and safe against reordering.
        let result = self
            .products
            .replace_one(
                doc! { "_id": sku as i64, "version": { "$lt": version as i64 } },
                &product,
            )
            .upsert(true)
            .await;

        match result {
            Ok(_) => {
                tracing::debug!(sku, version, "Product copy updated");
                Ok(())
            }
            Err(e) if is_duplicate_key(&e) => {
                tracing::debug!(sku, version, "Ignoring stale product version");
                Ok(())
            }
            Err(e) => Err(KafkaError::Handler(e.to_string())),
        }
    }
}

fn is_duplicate_key(e: &mongodb::error::Error) -> bool {
    match e.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(we)) => we.code == 11000,
        ErrorKind::Command(ce) => ce.code == 11000,
        _ => false,
    }
}
