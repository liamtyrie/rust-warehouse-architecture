//! Consumers: picked orders join the pack queue; the catalog copy is kept current.

use async_trait::async_trait;
use common_events::catalog::ProductDetailsChanged;
use common_events::picking::{OrderPicked, OrderPickingStarted};
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use mongodb::bson::{doc, DateTime};
use mongodb::error::{ErrorKind, WriteFailure};
use mongodb::Collection;

use crate::model::{JobStatus, PackJob, Product};

fn is_duplicate_key(e: &mongodb::error::Error) -> bool {
    match e.kind.as_ref() {
        ErrorKind::Write(WriteFailure::WriteError(we)) => we.code == 11000,
        ErrorKind::Command(ce) => ce.code == 11000,
        _ => false,
    }
}

/// `OrderPicked`: the order's totes are complete and it can be packed.
pub struct PickedIntake {
    jobs: Collection<PackJob>,
}

impl PickedIntake {
    pub fn new(jobs: Collection<PackJob>) -> Self {
        Self { jobs }
    }
}

#[async_trait]
impl MessageHandler for PickedIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;
        match incoming.event_type.as_str() {
            OrderPickingStarted::EVENT_TYPE => return Ok(()),
            OrderPicked::EVENT_TYPE => {}
            other => {
                return Err(KafkaError::Rejected(format!(
                    "unexpected event type {other}"
                )))
            }
        }
        let picked: OrderPicked = serde_json::from_value(incoming.payload)?;
        if picked.items.is_empty() {
            // Picked before picking said what's in each tote.
            tracing::warn!(
                order_id = picked.order_id,
                "Picked order has no tote contents; not packing it"
            );
            return Ok(());
        }
        let mut totes = picked.totes.clone();
        for item in &picked.items {
            if !totes.contains(&item.tote_id) {
                totes.push(item.tote_id.clone());
            }
        }
        let job = PackJob {
            order_id: picked.order_id.clone(),
            status: JobStatus::Waiting,
            totes,
            units: picked.items.iter().map(|i| i.quantity).sum(),
            items: picked.items,
            picked_at: DateTime::from_millis(picked.picked_at.timestamp_millis()),
            correlation_id: incoming.correlation_id,
            picked_event_id: incoming.event_id,
            packer_id: None,
            claimed_at: None,
            packed_at: None,
            packages: Vec::new(),
        };
        // The order id is the key, so a redelivery is a duplicate and changes nothing.
        match self.jobs.insert_one(&job).await {
            Ok(_) => {
                tracing::info!(order_id = job.order_id, units = job.units, "Ready to pack");
                Ok(())
            }
            Err(e) if is_duplicate_key(&e) => Ok(()),
            Err(e) => Err(KafkaError::Handler(e.to_string())),
        }
    }
}

/// Keeps pack's product copy current (sizes and weights, for cartons).
pub struct ProductReplicaHandler {
    products: Collection<Product>,
}

impl ProductReplicaHandler {
    pub fn new(products: Collection<Product>) -> Self {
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
        let product = Product::from(incoming.payload);
        // Replace only an older copy; a duplicate key means we hold this version or newer.
        match self
            .products
            .replace_one(
                doc! { "_id": product.sku as i64, "version": { "$lt": product.version as i64 } },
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
