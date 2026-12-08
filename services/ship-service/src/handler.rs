//! `OrderPacked`: an order's labelled packages reach the dock and are loaded.
//! `OrderPlaced`: the delivery services (installation, recycling) its customer chose, and the
//! delivery address, for the trailer manifests.

use async_trait::async_trait;
use common_events::orders::OrderPlaced;
use common_events::packing::OrderPacked;
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use mongodb::bson::{doc, to_bson};

use crate::dock::Dock;

pub struct PackedIntake {
    dock: Dock,
}

impl PackedIntake {
    pub fn new(dock: Dock) -> Self {
        Self { dock }
    }

    async fn on_packed(
        &self,
        incoming: &EventEnvelope<OrderPacked>,
    ) -> Result<(), common_outbox::OutboxError> {
        let Some(mut uow) = self.dock.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        if self.dock.load(&mut uow, incoming).await? {
            uow.commit().await?;
            tracing::info!(
                order_id = incoming.payload.order_id,
                packages = incoming.payload.packages.len(),
                "Loaded"
            );
        } else {
            uow.abort().await;
        }
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for PackedIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<OrderPacked> = serde_json::from_slice(payload)?;
        if incoming.event_type != OrderPacked::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.packages.is_empty() {
            return Err(KafkaError::Rejected("packed order with no packages".into()));
        }
        // Write conflicts (two orders loading onto the same trailer) are retried here.
        self.on_packed(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}

/// Remembers the delivery services chosen at checkout and the delivery address, so the
/// carrier's manifest says where each package goes and what to do there. Normally the order arrives long before its packages; if it
/// doesn't, the packages already loaded are updated too. Both writes are idempotent, so a
/// redelivered event changes nothing.
pub struct ServicesIntake {
    dock: Dock,
}

impl ServicesIntake {
    pub fn new(dock: Dock) -> Self {
        Self { dock }
    }

    async fn on_placed(&self, placed: &OrderPlaced) -> Result<(), mongodb::error::Error> {
        let lines = to_bson(&placed.services)?;
        let address = to_bson(&placed.delivery_address)?;
        self.dock
            .order_services
            .clone_with_type::<mongodb::bson::Document>()
            .update_one(
                doc! { "_id": &placed.order_id },
                doc! { "$set": { "lines": lines, "address": address } },
            )
            .upsert(true)
            .await?;
        for line in &placed.services {
            self.dock
                .packages
                .update_many(
                    doc! { "order_id": &placed.order_id, "skus": line.sku as i64 },
                    doc! { "$addToSet": { "services": { "$each": to_bson(&line.services)? } } },
                )
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for ServicesIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<OrderPlaced> = serde_json::from_slice(payload)?;
        if incoming.event_type != OrderPlaced::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.services.is_empty() && incoming.payload.delivery_address.is_none() {
            return Ok(());
        }
        self.on_placed(&incoming.payload)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
