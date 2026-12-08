//! `TrailerDeparted`: a trailer of large items has left the building for the hub. Amazon
//! Logistics trailers aren't the partner's, so they're ignored.

use async_trait::async_trait;
use common_events::packing::Carrier;
use common_events::shipping::TrailerDeparted;
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};

use crate::hub::{Hub, HubError};

pub struct ManifestIntake {
    hub: Hub,
}

impl ManifestIntake {
    pub fn new(hub: Hub) -> Self {
        Self { hub }
    }

    async fn on_manifest(&self, incoming: &EventEnvelope<TrailerDeparted>) -> Result<(), HubError> {
        // Records the event as handled in the same transaction, so a redelivery is skipped.
        let Some(mut uow) = self.hub.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        match self.hub.take_manifest(&mut uow, &incoming.payload).await {
            Ok(()) => {
                uow.commit().await?;
                tracing::info!(
                    trailer_id = incoming.payload.trailer_id,
                    parcels = incoming.payload.packages.len(),
                    "Linehaul on its way to the hub"
                );
                Ok(())
            }
            Err(e) => {
                uow.abort().await;
                Err(e)
            }
        }
    }
}

#[async_trait]
impl MessageHandler for ManifestIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<TrailerDeparted> = serde_json::from_slice(payload)?;
        if incoming.event_type != TrailerDeparted::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.carrier != Carrier::TwoPerson {
            return Ok(());
        }
        self.on_manifest(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
