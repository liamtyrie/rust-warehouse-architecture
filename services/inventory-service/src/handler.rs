use async_trait::async_trait;
use chrono::Utc;
use common_events::{
    icqa::{BinCounted, CountRequested},
    inventory::{MovementReason, StockAdjusted, StockLevelChanged},
    orders::OrderPlaced,
    picking::{ItemPicked, PickShorted},
    stow::ItemStowed,
    DomainEvent, EventEnvelope,
};
use common_kafka::MessageHandler;
use common_kafka::{KafkaError, KafkaResult};
use common_outbox::{Outbox, OutboxError, UnitOfWork};
use mongodb::{
    bson::{doc, DateTime},
    options::ReturnDocument,
    Collection,
};

use crate::allocation::{AllocationError, Allocations, RequestStatus};
use crate::model::{BinStock, LedgerEntry, SkuStock};

#[derive(Debug, thiserror::Error)]
enum InventoryError {
    #[error(transparent)]
    Outbox(#[from] OutboxError),
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
    #[error(transparent)]
    Allocation(#[from] AllocationError),
    #[error("Upsert returned no document for {0}")]
    MissingDocument(String),
}

/// Keeps the stock ledger and balances up to date from movement events.
pub struct InventoryHandler {
    outbox: Outbox,
    bin_stock: Collection<BinStock>,
    sku_stock: Collection<SkuStock>,
    ledger: Collection<LedgerEntry>,
    allocations: Allocations,
}

impl InventoryHandler {
    pub fn new(outbox: Outbox) -> Self {
        let db = outbox.database();
        Self {
            bin_stock: db.collection("bin_stock"),
            sku_stock: db.collection("sku_stock"),
            ledger: db.collection("ledger"),
            allocations: Allocations::new(db),
            outbox,
        }
    }

    /// Stock goes up when items are stowed, and backorders waiting for that SKU are retried in
    /// the same transaction.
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
        let filled = self
            .allocations
            .retry_backorders(&mut uow, stowed.sku, incoming)
            .await?;

        uow.commit().await?;

        if !filled.is_empty() {
            tracing::info!(sku = stowed.sku, orders = ?filled, "Backorders allocated");
        }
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

/// Allocates new orders (`OrderPlaced`), or backorders them until stock arrives.
pub struct OrderHandler {
    outbox: Outbox,
    allocations: Allocations,
}

impl OrderHandler {
    pub fn new(outbox: Outbox) -> Self {
        Self {
            allocations: Allocations::new(outbox.database()),
            outbox,
        }
    }

    async fn on_order_placed(
        &self,
        incoming: &EventEnvelope<OrderPlaced>,
    ) -> Result<(), InventoryError> {
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            tracing::info!(
                event_id = incoming.event_id,
                "Already allocated, skipping duplicate"
            );
            return Ok(());
        };
        let status = self.allocations.place(&mut uow, incoming).await?;
        uow.commit().await?;

        let order_id = &incoming.payload.order_id;
        match status {
            Some(RequestStatus::Allocated) => tracing::info!(order_id, "Order allocated"),
            Some(RequestStatus::Pending) => tracing::info!(order_id, "Order backordered"),
            None => tracing::info!(order_id, "Order already known, skipping"),
        }
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for OrderHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<OrderPlaced> = serde_json::from_slice(payload)?;
        if incoming.event_type != OrderPlaced::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        let order = &incoming.payload;
        if order.lines.is_empty() || order.lines.iter().all(|l| l.quantity == 0) {
            return Err(KafkaError::Rejected(format!(
                "order {} has nothing to allocate",
                order.order_id
            )));
        }
        // Write conflicts with stow (or another order for the same SKU) land here and are
        // retried; the loser re-reads the stock and decides again.
        self.on_order_placed(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}

/// Takes picked units out of stock (`ItemPicked`). They were reserved for the order, so the
/// reservation is released in the same transaction as `on_hand` goes down.
pub struct PickHandler(pub InventoryHandler);

impl PickHandler {
    async fn on_item_picked(
        &self,
        incoming: &EventEnvelope<ItemPicked>,
    ) -> Result<(), InventoryError> {
        let inventory = &self.0;
        let Some(mut uow) = inventory.outbox.begin_for_event(incoming).await? else {
            tracing::info!(
                event_id = incoming.event_id,
                "Already applied, skipping duplicate"
            );
            return Ok(());
        };
        let picked = &incoming.payload;
        let units = i64::from(picked.quantity);
        let change = inventory
            .apply_movement(
                &mut uow,
                incoming,
                picked.sku,
                &picked.bin_id,
                -units,
                MovementReason::Pick,
            )
            .await?;
        inventory
            .bin_stock
            .update_one(
                doc! { "_id": BinStock::key(picked.sku, &picked.bin_id) },
                doc! { "$inc": { "reserved": -units } },
            )
            .session(uow.session())
            .await?;
        inventory
            .sku_stock
            .update_one(
                doc! { "_id": picked.sku as i64 },
                doc! { "$inc": { "reserved": -units } },
            )
            .session(uow.session())
            .await?;
        uow.commit().await?;

        if change.bin_on_hand < 0 {
            // Picked more than the books said was there: the books were wrong. A count will
            // put them right; make it visible meanwhile.
            tracing::warn!(
                sku = picked.sku,
                bin_id = picked.bin_id,
                bin_on_hand = change.bin_on_hand,
                "Bin went negative"
            );
        }
        tracing::info!(
            order_id = picked.order_id,
            sku = picked.sku,
            bin_id = picked.bin_id,
            quantity = picked.quantity,
            bin_on_hand = change.bin_on_hand,
            "Picked out of stock"
        );
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for PickHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ItemPicked> = serde_json::from_slice(payload)?;
        if incoming.event_type != ItemPicked::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.quantity == 0 {
            return Err(KafkaError::Rejected("picked quantity is zero".into()));
        }
        self.on_item_picked(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}

/// Short picks (`PickShorted`): the missing units' reservation is released and they're reserved
/// again for the order elsewhere, or wait for stock.
pub struct ShortHandler(pub InventoryHandler);

impl ShortHandler {
    async fn on_pick_shorted(
        &self,
        incoming: &EventEnvelope<PickShorted>,
    ) -> Result<(), InventoryError> {
        let inventory = &self.0;
        let Some(mut uow) = inventory.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        let status = inventory.allocations.replace(&mut uow, incoming).await?;
        uow.commit().await?;

        let short = &incoming.payload;
        match status {
            Some(RequestStatus::Allocated) => tracing::info!(
                order_id = short.order_id,
                sku = short.sku,
                missing = short.missing(),
                "Short pick replaced from another bin"
            ),
            Some(RequestStatus::Pending) => tracing::info!(
                order_id = short.order_id,
                sku = short.sku,
                missing = short.missing(),
                "Short pick waiting for stock"
            ),
            None => {}
        }
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for ShortHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<PickShorted> = serde_json::from_slice(payload)?;
        if incoming.event_type != PickShorted::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        if incoming.payload.missing() == 0 {
            return Err(KafkaError::Rejected(
                "short pick with nothing missing".into(),
            ));
        }
        self.on_pick_shorted(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}

/// ICQA counts. `CountRequested` puts the bin + SKU on hold (nothing new is reserved there);
/// `BinCounted` corrects the books to the count, releases the hold and retries anything
/// waiting for the SKU.
///
/// Holds are a counter rather than a flag, so overlapping counts of the same bin each hold it
/// until they're done.
pub struct CountHandler(pub InventoryHandler);

impl CountHandler {
    async fn on_count_requested(
        &self,
        incoming: &EventEnvelope<CountRequested>,
    ) -> Result<(), InventoryError> {
        let inventory = &self.0;
        let Some(mut uow) = inventory.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        let request = &incoming.payload;
        inventory
            .bin_stock
            .update_one(
                doc! { "_id": BinStock::key(request.sku, &request.bin_id) },
                doc! {
                    "$inc": { "holds": 1_i64 },
                    "$setOnInsert": {
                        "sku": request.sku as i64,
                        "bin_id": &request.bin_id,
                        "on_hand": 0_i64,
                        "reserved": 0_i64,
                        "updated_at": DateTime::now(),
                    },
                },
            )
            .upsert(true)
            .session(uow.session())
            .await?;
        uow.commit().await?;
        tracing::info!(
            bin_id = request.bin_id,
            sku = request.sku,
            count_id = request.count_id,
            "Bin on hold for a count"
        );
        Ok(())
    }

    async fn on_bin_counted(
        &self,
        incoming: &EventEnvelope<BinCounted>,
    ) -> Result<(), InventoryError> {
        let inventory = &self.0;
        let Some(mut uow) = inventory.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        let count = &incoming.payload;
        let key = BinStock::key(count.sku, &count.bin_id);
        let books_before = inventory
            .bin_stock
            .find_one(doc! { "_id": &key })
            .session(uow.session())
            .await?
            .map_or(0, |b| b.on_hand);
        let counted = i64::from(count.counted);
        let delta = counted - books_before;
        if delta != 0 {
            inventory
                .apply_movement(
                    &mut uow,
                    incoming,
                    count.sku,
                    &count.bin_id,
                    delta,
                    MovementReason::Adjustment,
                )
                .await?;
        }
        inventory
            .bin_stock
            .update_one(
                doc! { "_id": &key, "holds": { "$gt": 0 } },
                doc! { "$inc": { "holds": -1_i64 } },
            )
            .session(uow.session())
            .await?;
        uow.publish(&EventEnvelope::caused_by(
            StockAdjusted {
                count_id: count.count_id.clone(),
                sku: count.sku,
                bin_id: count.bin_id.clone(),
                books_before,
                counted,
                delta,
                adjusted_at: Utc::now(),
            },
            incoming,
        ))
        .await?;
        // The bin is back in play (and may hold more than we thought).
        let filled = inventory
            .allocations
            .retry_backorders(&mut uow, count.sku, incoming)
            .await?;
        uow.commit().await?;

        if !filled.is_empty() {
            tracing::info!(sku = count.sku, orders = ?filled, "Waiting orders allocated after count");
        }
        tracing::info!(
            bin_id = count.bin_id,
            sku = count.sku,
            books_before,
            counted,
            delta,
            "Books corrected to count"
        );
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for CountHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;
        let result = match incoming.event_type.as_str() {
            CountRequested::EVENT_TYPE => {
                self.on_count_requested(&serde_json::from_slice(payload)?)
                    .await
            }
            BinCounted::EVENT_TYPE => self.on_bin_counted(&serde_json::from_slice(payload)?).await,
            other => {
                return Err(KafkaError::Rejected(format!(
                    "unexpected event type {other}"
                )))
            }
        };
        result.map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
