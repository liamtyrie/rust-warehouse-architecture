use async_trait::async_trait;
use chrono::Utc;
use common_events::problem_solve::{ProblemReported, ProblemResolved, ProblemSource, Resolution};
use common_events::{inbound::ItemsReceived, stow::ItemStowed, DomainEvent, EventEnvelope};
use common_kafka::MessageHandler;
use common_kafka::{KafkaError, KafkaResult};
use common_outbox::{Outbox, OutboxError};
use mongodb::{
    bson::{doc, DateTime},
    Collection,
};
use uuid::Uuid;

use crate::bins;
use crate::model::{Bay, Bin, Item, ProductReplica, StowedItem};

#[derive(Debug, thiserror::Error)]
enum StowError {
    #[error(transparent)]
    Outbox(#[from] OutboxError),
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
    /// The catalog event for this SKU hasn't reached us yet. Worth retrying for a while.
    #[error("No product details for sku {0} yet")]
    UnknownProduct(u64),
}

/// Something to put away: a delivery from receive, or units released from Problem Solve.
struct StowRequest<'a> {
    receipt_id: &'a str,
    sku: u64,
    quantity: u32,
}

/// Reacts to `ItemsReceived` by putting the stock away and emitting one `ItemStowed` per bin.
/// Anything that can't be placed is sent to Problem Solve (`ProblemReported`).
#[derive(Clone)]
pub struct StowHandler {
    outbox: Outbox,
    bins: Collection<Bin>,
    bays: Collection<Bay>,
    products: Collection<ProductReplica>,
    stowed_items: Collection<StowedItem>,
}

impl StowHandler {
    pub fn new(outbox: Outbox) -> Self {
        let db = outbox.database();
        Self {
            bins: db.collection("bins"),
            bays: db.collection("bays"),
            products: db.collection("products"),
            stowed_items: db.collection("stowed_items"),
            outbox,
        }
    }

    pub fn bins(&self) -> &Collection<Bin> {
        &self.bins
    }

    pub fn bays(&self) -> &Collection<Bay> {
        &self.bays
    }

    pub fn products(&self) -> &Collection<ProductReplica> {
        &self.products
    }

    /// Everything below happens in one transaction: marking the incoming event as processed,
    /// reserving bin space, recording the put-away and staging the outgoing events (including
    /// any units sent to Problem Solve). A crash at any point leaves no trace, and the
    /// redelivered message starts again from scratch.
    async fn stow<E>(
        &self,
        incoming: &EventEnvelope<E>,
        received: StowRequest<'_>,
    ) -> Result<(), StowError> {
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            tracing::info!(
                event_id = incoming.event_id,
                "Already stowed, skipping duplicate"
            );
            return Ok(());
        };

        let product = self
            .products
            .find_one(doc! { "_id": received.sku as i64 })
            .session(uow.session())
            .await?
            .ok_or(StowError::UnknownProduct(received.sku))?;
        let item = Item::from(&product);

        let allocation = bins::allocate(
            &self.bins,
            &self.bays,
            uow.session(),
            &item,
            received.quantity,
        )
        .await?;

        for (bin_id, quantity) in &allocation.placements {
            let stowed = ItemStowed {
                stow_id: Uuid::new_v4().to_string(),
                receipt_id: received.receipt_id.to_string(),
                sku: received.sku,
                quantity: *quantity,
                bin_id: bin_id.clone(),
                stowed_at: Utc::now(),
            };

            self.stowed_items
                .insert_one(StowedItem {
                    stow_id: stowed.stow_id.clone(),
                    receipt_id: stowed.receipt_id.clone(),
                    sku: stowed.sku,
                    quantity: stowed.quantity,
                    bin_id: stowed.bin_id.clone(),
                    stowed_at: DateTime::from_millis(stowed.stowed_at.timestamp_millis()),
                    correlation_id: incoming.correlation_id.clone(),
                })
                .session(uow.session())
                .await?;

            uow.publish(&EventEnvelope::caused_by(stowed, incoming))
                .await?;
        }

        // What didn't fit goes to Problem Solve, in the same transaction as what did.
        if let Some(shortfall) = &allocation.shortfall {
            uow.publish(&EventEnvelope::caused_by(
                ProblemReported {
                    problem_id: Uuid::new_v4().to_string(),
                    source: ProblemSource::Stow,
                    reason: shortfall.reason,
                    detail: shortfall.detail.clone(),
                    receipt_id: received.receipt_id.to_string(),
                    sku: received.sku,
                    quantity: shortfall.units,
                    reported_at: Utc::now(),
                },
                incoming,
            ))
            .await?;
        }

        uow.commit().await?;

        tracing::info!(
            receipt_id = received.receipt_id,
            sku = received.sku,
            product = product.name,
            quantity = received.quantity,
            bins = ?allocation.placements,
            "Stowed"
        );
        if let Some(shortfall) = allocation.shortfall {
            tracing::warn!(
                receipt_id = received.receipt_id,
                sku = received.sku,
                units = shortfall.units,
                reason = ?shortfall.reason,
                "Sent to Problem Solve: {}",
                shortfall.detail
            );
        }
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for StowHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ItemsReceived> = serde_json::from_slice(payload)?;

        if incoming.event_type != ItemsReceived::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.quantity == 0 {
            return Err(KafkaError::Rejected("received quantity is zero".into()));
        }

        let request = StowRequest {
            receipt_id: &incoming.payload.receipt_id,
            sku: incoming.payload.sku,
            quantity: incoming.payload.quantity,
        };
        // Units that can't be placed don't fail the message (they go to Problem Solve), so
        // anything left here is transient: write conflicts, DB blips, or a product whose
        // catalog entry is still in flight. Retried, then dead-lettered.
        self.stow(&incoming, request)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}

/// Reacts to `ProblemResolved`: a "restow" decision sends the units back to stow. Other
/// resolutions mean the stock leaves the building, which isn't stow's business.
pub struct RestowHandler(pub StowHandler);

#[async_trait]
impl MessageHandler for RestowHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ProblemResolved> = serde_json::from_slice(payload)?;
        if incoming.event_type != ProblemResolved::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.resolution != Resolution::Restow || incoming.payload.quantity == 0 {
            return Ok(());
        }
        let request = StowRequest {
            receipt_id: &incoming.payload.receipt_id,
            sku: incoming.payload.sku,
            quantity: incoming.payload.quantity,
        };
        self.0
            .stow(&incoming, request)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
