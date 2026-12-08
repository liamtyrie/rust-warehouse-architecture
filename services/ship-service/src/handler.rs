//! `OrderPacked`: an order's labelled packages reach the dock and are loaded.

use async_trait::async_trait;
use common_events::packing::OrderPacked;
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};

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
