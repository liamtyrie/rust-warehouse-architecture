//! Order's local copy of the catalog, kept from `ProductDetailsChanged` so placing an order never
//! has to call the catalog service. Same version-guarded upsert as stow's copy.

use async_trait::async_trait;
use common_events::{catalog::ProductDetailsChanged, DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use mongodb::{bson::doc, error::ErrorKind, error::WriteFailure, Collection};

use crate::model::ProductName;

pub struct ProductReplicaHandler {
    products: Collection<ProductName>,
}

impl ProductReplicaHandler {
    pub fn new(products: Collection<ProductName>) -> Self {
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
        let p = incoming.payload;
        let product = ProductName {
            sku: p.sku,
            version: p.version,
            name: p.name,
            category: p.category,
        };
        // Replace only an older copy; a duplicate-key error means we already hold this version
        // or newer, so the event is stale.
        match self
            .products
            .replace_one(
                doc! { "_id": p.sku as i64, "version": { "$lt": p.version as i64 } },
                &product,
            )
            .upsert(true)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if is_duplicate_key(&e) => Ok(()),
            Err(e) => Err(KafkaError::Handler(e.to_string())),
        }
    }
}

pub fn is_duplicate_key(e: &mongodb::error::Error) -> bool {
    match e.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(we)) => we.code == 11000,
        ErrorKind::Command(ce) => ce.code == 11000,
        _ => false,
    }
}
