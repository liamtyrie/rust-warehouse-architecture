use async_trait::async_trait;
use chrono::Utc;
use common_error::error::{KafkaError, KafkaResult};
use common_events::{
    inventory::{MovementReason, StockLevelChanged},
    stow::ItemStowed,
    DomainEvent, EventEnvelope,
};
use common_kafka::MessageHandler;
use common_outbox::{Outbox, OutboxError, UnitOfWork};
use mongodb::{
    bson::{doc, DateTime},
    options::ReturnDocument,
    Collection,
};

use crate::model::{BinStock, LedgerEntry, SkuStock};

#[derive(Debug, thiserror::Error)]
enum InventoryError {
    #[error(transparent)]
    Outbox(#[from] OutboxError),
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
    #[error("Upsert returned no document for {0}")]
    MissingDocument(String),
}

/// Keeps the stock ledger and balances up to date from movement events.
pub struct InventoryHandler {
    outbox: Outbox,
    bin_stock: Collection<BinStock>,
    sku_stock: Collection<SkuStock>,
    ledger: Collection<LedgerEntry>,
}

impl InventoryHandler {
    pub fn new(outbox: Outbox) -> Self {
        let db = outbox.database();
        Self {
            bin_stock: db.collection("bin_stock"),
            sku_stock: db.collection("sku_stock"),
            ledger: db.collection("ledger"),
            outbox,
        }
    }

    /// Stock goes up when items are stowed.
    async fn on_item_stowed(
        &self,
        incoming: &EventEnvelope<ItemStowed>,
    ) -> Result<(), InventoryError> {
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            tracing::info!(
                event_id = incoming.event_id,
                "Already applied, skipping duplicate"
            );
            return Ok(());
        };

        let stowed = &incoming.payload;
        let change = self
            .apply_movement(
                &mut uow,
                incoming,
                stowed.sku,
                &stowed.bin_id,
                i64::from(stowed.quantity),
                MovementReason::Stow,
            )
            .await?;

        uow.commit().await?;

        tracing::info!(
            sku = change.sku,
            bin_id = change.bin_id,
            delta = change.delta,
            bin_on_hand = change.bin_on_hand,
            sku_on_hand = change.sku_on_hand,
            "Stock updated"
        );
        Ok(())
    }

    /// Apply a stock movement within the caller's transaction: update both balances, append to
    /// the ledger and stage a `StockLevelChanged` event.
    ///
    /// Balances are changed with `$inc`, which commutes, so totals are correct regardless of the
    /// order movements arrive in. Pick/adjustment handlers will reuse this with negative deltas.
    async fn apply_movement<C>(
        &self,
        uow: &mut UnitOfWork,
        cause: &EventEnvelope<C>,
        sku: u64,
        bin_id: &str,
        delta: i64,
        reason: MovementReason,
    ) -> Result<StockLevelChanged, InventoryError> {
        let now = DateTime::now();
        let bin_key = BinStock::key(sku, bin_id);

        let bin = self
            .bin_stock
            .find_one_and_update(
                doc! { "_id": &bin_key },
                doc! {
                    "$inc": { "on_hand": delta },
                    "$set": { "updated_at": now },
                    "$setOnInsert": { "sku": sku as i64, "bin_id": bin_id },
                },
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
            .ok_or_else(|| InventoryError::MissingDocument(bin_key))?;

        let total = self
            .sku_stock
            .find_one_and_update(
                doc! { "_id": sku as i64 },
                doc! {
                    "$inc": { "on_hand": delta },
                    "$set": { "updated_at": now },
                    "$setOnInsert": { "reserved": 0_i64 },
                },
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
            .ok_or_else(|| InventoryError::MissingDocument(sku.to_string()))?;

        self.ledger
            .insert_one(LedgerEntry {
                movement_id: cause.event_id.clone(),
                sku,
                bin_id: bin_id.to_string(),
                delta,
                reason,
                bin_on_hand_after: bin.on_hand,
                sku_on_hand_after: total.on_hand,
                correlation_id: cause.correlation_id.clone(),
                occurred_at: now,
            })
            .session(uow.session())
            .await?;

        let change = StockLevelChanged {
            movement_id: cause.event_id.clone(),
            sku,
            bin_id: bin_id.to_string(),
            delta,
            bin_on_hand: bin.on_hand,
            sku_on_hand: total.on_hand,
            reason,
            occurred_at: Utc::now(),
        };
        uow.publish(&EventEnvelope::caused_by(change.clone(), cause))
            .await?;

        Ok(change)
    }
}

#[async_trait]
impl MessageHandler for InventoryHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ItemStowed> = serde_json::from_slice(payload)?;

        if incoming.event_type != ItemStowed::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.quantity == 0 {
            return Err(KafkaError::Rejected("stowed quantity is zero".into()));
        }

        self.on_item_stowed(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
