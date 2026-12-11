use async_trait::async_trait;
use chrono::Utc;
use common_events::Sku;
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
    bson::{doc, to_bson, DateTime, Document},
    options::ReturnDocument,
    Collection,
};

use crate::allocation::{AllocationError, Allocations, RequestStatus};
use crate::model::{BinStock, LedgerEntry, SkuStock};

/// One change to a bin's stock, and when it happened in the building.
struct Movement<'a> {
    sku: Sku,
    bin_id: &'a str,
    delta: i64,
    reason: MovementReason,
    at: chrono::DateTime<Utc>,
}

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
                Movement {
                    sku: stowed.sku,
                    bin_id: &stowed.bin_id,
                    delta: i64::from(stowed.quantity),
                    reason: MovementReason::Stow,
                    at: stowed.stowed_at,
                },
            )
            .await?;
        let filled = self
            .allocations
            .retry_backorders(&mut uow, stowed.sku, incoming)
            .await?;

        uow.commit().await?;

        if !filled.is_empty() {
            tracing::info!(sku = %stowed.sku, orders = ?filled, "Backorders allocated");
        }
        tracing::info!(
            sku = %change.sku,
            bin_id = change.bin_id,
            delta = change.delta,
            bin_on_hand = change.bin_on_hand,
            sku_on_hand = change.sku_on_hand,
            "Stock updated"
        );
        Ok(())
    }

    /// Release `units` of a pick's reservation, in the bin and for the SKU.
    async fn release_reservation(
        &self,
        uow: &mut UnitOfWork,
        sku: Sku,
        bin_key: &str,
        units: i64,
    ) -> Result<(), InventoryError> {
        self.bin_stock
            .update_one(
                doc! { "_id": bin_key },
                doc! { "$inc": { "reserved": -units } },
            )
            .session(uow.session())
            .await?;
        self.sku_stock
            .update_one(doc! { "_id": sku }, doc! { "$inc": { "reserved": -units } })
            .session(uow.session())
            .await?;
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
        movement: Movement<'_>,
    ) -> Result<StockLevelChanged, InventoryError> {
        let Movement {
            sku,
            bin_id,
            delta,
            reason,
            at: event_at,
        } = movement;
        let now = DateTime::now();
        let bin_key = BinStock::key(sku, bin_id);

        let bin = self
            .bin_stock
            .find_one_and_update(
                doc! { "_id": &bin_key },
                doc! {
                    "$inc": { "on_hand": delta },
                    "$set": { "updated_at": now },
                    "$setOnInsert": { "sku": sku, "bin_id": bin_id },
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
                doc! { "_id": sku },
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
                event_at: Some(DateTime::from_millis(event_at.timestamp_millis())),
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
        let key = BinStock::key(picked.sku, &picked.bin_id);
        let picked_at = DateTime::from_millis(picked.picked_at.timestamp_millis());
        // Picks and counts arrive on different topics. If the bin was counted after this pick,
        // the count already left these units out: only the reservation is released.
        let counted_at = inventory
            .bin_stock
            .find_one(doc! { "_id": &key })
            .session(uow.session())
            .await?
            .and_then(|b| b.counted_at);
        if let Some(counted_at) = counted_at.filter(|c| *c >= picked_at) {
            inventory
                .release_reservation(&mut uow, picked.sku, &key, units)
                .await?;
            uow.commit().await?;
            tracing::info!(
                order_id = picked.order_id,
                sku = %picked.sku,
                bin_id = picked.bin_id,
                quantity = picked.quantity,
                counted_at = %counted_at,
                "Pick arrived after a later count of its bin, which already took it into account"
            );
            return Ok(());
        }
        let change = inventory
            .apply_movement(
                &mut uow,
                incoming,
                Movement {
                    sku: picked.sku,
                    bin_id: &picked.bin_id,
                    delta: -units,
                    reason: MovementReason::Pick,
                    at: picked.picked_at,
                },
            )
            .await?;
        inventory
            .release_reservation(&mut uow, picked.sku, &key, units)
            .await?;
        uow.commit().await?;

        if change.bin_on_hand < 0 {
            // Picked more than the books said was there: the books were wrong. A count will
            // put them right; make it visible meanwhile.
            tracing::warn!(
                sku = %picked.sku,
                bin_id = picked.bin_id,
                bin_on_hand = change.bin_on_hand,
                "Bin went negative"
            );
        }
        tracing::info!(
            order_id = picked.order_id,
            sku = %picked.sku,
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
                sku = %short.sku,
                missing = short.missing(),
                "Short pick replaced from another bin"
            ),
            Some(RequestStatus::Pending) => tracing::info!(
                order_id = short.order_id,
                sku = %short.sku,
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
                        "sku": request.sku,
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
            sku = %request.sku,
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
        let counted_at = DateTime::from_millis(count.counted_at.timestamp_millis());
        let bin = inventory
            .bin_stock
            .find_one(doc! { "_id": &key })
            .session(uow.session())
            .await?;
        let on_hand = bin.as_ref().map_or(0, |b| b.on_hand);
        // A later count of this bin has already been applied: this one is out of date.
        let superseded = bin
            .as_ref()
            .and_then(|b| b.counted_at)
            .is_some_and(|last| last >= counted_at);
        // Picks made after the count but recorded before it: the counter didn't see those
        // units leave, and the books already have, so they stay off.
        let picked_since = if superseded {
            0
        } else {
            picked_since(inventory, &mut uow, count.sku, &count.bin_id, counted_at).await?
        };
        // The books as they stood when the counter counted.
        let books_before = on_hand + picked_since;
        let counted = i64::from(count.counted);
        let delta = if superseded {
            0
        } else {
            counted - books_before
        };
        if delta != 0 {
            inventory
                .apply_movement(
                    &mut uow,
                    incoming,
                    Movement {
                        sku: count.sku,
                        bin_id: &count.bin_id,
                        delta,
                        reason: MovementReason::Adjustment,
                        at: count.counted_at,
                    },
                )
                .await?;
        }
        if superseded {
            tracing::warn!(
                bin_id = count.bin_id,
                sku = %count.sku,
                "Count arrived after a later count of the same bin; books left as they are"
            );
        }
        inventory
            .bin_stock
            .update_one(
                doc! { "_id": &key, "holds": { "$gt": 0 } },
                doc! { "$inc": { "holds": -1_i64 } },
            )
            .session(uow.session())
            .await?;
        // Picks made before this moment are in the count (see `PickHandler`).
        inventory
            .bin_stock
            .update_one(
                doc! { "_id": &key },
                doc! { "$max": {
                    "counted_at": DateTime::from_millis(count.counted_at.timestamp_millis())
                } },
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
            tracing::info!(sku = %count.sku, orders = ?filled, "Waiting orders allocated after count");
        }
        tracing::info!(
            bin_id = count.bin_id,
            sku = %count.sku,
            books_before,
            counted,
            delta,
            "Books corrected to count"
        );
        Ok(())
    }
}

/// Units picked from a bin after `since` that the books already reflect (as a positive number).
async fn picked_since(
    inventory: &InventoryHandler,
    uow: &mut UnitOfWork,
    sku: Sku,
    bin_id: &str,
    since: DateTime,
) -> Result<i64, InventoryError> {
    let mut cursor = inventory
        .ledger
        .clone_with_type::<Document>()
        .aggregate([
            doc! { "$match": {
                "sku": sku,
                "bin_id": bin_id,
                "reason": to_bson(&MovementReason::Pick).map_err(mongodb::error::Error::from)?,
                "event_at": { "$gt": since },
            } },
            doc! { "$group": { "_id": null, "units": { "$sum": "$delta" } } },
        ])
        .session(uow.session())
        .await?;
    let total = match cursor.next(uow.session()).await.transpose()? {
        Some(row) => row
            .get_i64("units")
            .or_else(|_| row.get_i32("units").map(i64::from))
            .unwrap_or(0),
        None => 0,
    };
    Ok(-total)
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    /// Needs MongoDB running as a replica set (`docker compose up`), for transactions. Uses a
    /// database of its own and drops it. Run with `cargo test -p inventory-service -- --ignored`.
    #[tokio::test]
    #[ignore = "needs MongoDB"]
    async fn picks_and_counts_agree_whichever_arrives_first() {
        let name = format!(
            "warehouse_test_{}",
            Utc::now().timestamp_nanos_opt().unwrap()
        );
        let db = common_outbox::connect(&name).await.unwrap();
        let outbox = Outbox::new(db.clone());
        let picks = PickHandler(InventoryHandler::new(outbox.clone()));
        let counts = CountHandler(InventoryHandler::new(outbox.clone()));
        let start = Utc::now() - Duration::hours(1);

        // Each bin holds 10, 1 of them reserved for an order.
        for bin in ["EARLY", "LATE", "OLD"] {
            db.collection::<Document>("bin_stock")
                .insert_one(doc! {
                    "_id": BinStock::key(Sku::example(7), bin), "sku": Sku::example(7), "bin_id": bin,
                    "on_hand": 10_i64, "reserved": 1_i64, "updated_at": DateTime::now(),
                })
                .await
                .unwrap();
        }
        db.collection::<Document>("sku_stock")
            .insert_one(doc! { "_id": Sku::example(7), "on_hand": 30_i64, "reserved": 3_i64 })
            .await
            .unwrap();

        let pick = |bin: &str, minutes: i64| {
            EventEnvelope::new(ItemPicked {
                pick_id: format!("pick-{bin}"),
                pick_list_id: "list".into(),
                order_id: "order".into(),
                sku: Sku::example(7),
                bin_id: bin.into(),
                quantity: 1,
                tote_id: "tote".into(),
                picker_id: "picker".into(),
                picked_at: start + Duration::minutes(minutes),
            })
        };
        let count = |bin: &str, counted: u32, minutes: i64| {
            EventEnvelope::new(BinCounted {
                count_id: format!("count-{bin}-{minutes}"),
                sku: Sku::example(7),
                bin_id: bin.into(),
                counted,
                counter_id: "counter".into(),
                counted_at: start + Duration::minutes(minutes),
            })
        };
        let on_hand = |bin: &'static str| {
            let db = db.clone();
            async move {
                db.collection::<Document>("bin_stock")
                    .find_one(doc! { "_id": BinStock::key(Sku::example(7), bin) })
                    .await
                    .unwrap()
                    .unwrap()
                    .get_i64("on_hand")
                    .unwrap()
            }
        };

        // Picked at :01, counted at :02 (9 left), but the count is recorded first.
        counts.on_bin_counted(&count("EARLY", 9, 2)).await.unwrap();
        picks.on_item_picked(&pick("EARLY", 1)).await.unwrap();
        // Counted at :02 (10 there), picked at :03, but the pick is recorded first.
        picks.on_item_picked(&pick("LATE", 3)).await.unwrap();
        counts.on_bin_counted(&count("LATE", 10, 2)).await.unwrap();
        // Two counts, recorded newest first: the older one changes nothing.
        counts.on_bin_counted(&count("OLD", 8, 5)).await.unwrap();
        counts.on_bin_counted(&count("OLD", 12, 4)).await.unwrap();

        let results = (
            on_hand("EARLY").await,
            on_hand("LATE").await,
            on_hand("OLD").await,
        );
        let reserved = db
            .collection::<Document>("sku_stock")
            .find_one(doc! { "_id": Sku::example(7) })
            .await
            .unwrap()
            .unwrap()
            .get_i64("reserved")
            .unwrap();
        db.drop().await.unwrap();

        assert_eq!(results, (9, 9, 8));
        // Both picks released their reservation, whether or not they moved stock.
        assert_eq!(reserved, 1);
    }
}
