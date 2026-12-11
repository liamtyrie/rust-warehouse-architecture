//! Frees bin space when stock is picked out (`ItemPicked`), and corrects it when a count finds
//! the books were wrong (`StockAdjusted`).
//!
//! Stow owns bin capacity, so it has to hear about stock leaving as well as arriving, or the
//! building only ever fills up.

use async_trait::async_trait;
use common_events::{inventory::StockAdjusted, picking::ItemPicked, DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use common_outbox::{Outbox, OutboxError};
use mongodb::bson::doc;
use mongodb::Collection;

use crate::bins::{contents_key, space_key};
use crate::model::{Bay, Bin, Footprint, Item, ProductReplica};

#[derive(Debug, thiserror::Error)]
enum PickError {
    #[error(transparent)]
    Outbox(#[from] OutboxError),
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
    #[error("No product details for sku {0}")]
    UnknownProduct(u64),
}

/// Stock leaving bins (picks) and corrections (counts). One handler type, registered for both
/// topics.
pub struct PickHandler {
    outbox: Outbox,
    bins: Collection<Bin>,
    bays: Collection<Bay>,
    products: Collection<ProductReplica>,
}

impl PickHandler {
    pub fn new(outbox: Outbox) -> Self {
        let db = outbox.database();
        Self {
            bins: db.collection("bins"),
            bays: db.collection("bays"),
            products: db.collection("products"),
            outbox,
        }
    }

    /// Give back the units' volume and weight to the bin (and its bay).
    async fn on_item_picked(&self, incoming: &EventEnvelope<ItemPicked>) -> Result<(), PickError> {
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        let picked = &incoming.payload;
        self.change_units(
            &mut uow,
            picked.sku,
            &picked.bin_id,
            -i64::from(picked.quantity),
        )
        .await?;
        uow.commit().await?;
        Ok(())
    }

    /// A count corrected the books: the bin holds `delta` more (or fewer) units than stow
    /// thought, so its space is corrected too.
    async fn on_stock_adjusted(
        &self,
        incoming: &EventEnvelope<StockAdjusted>,
    ) -> Result<(), PickError> {
        let adjusted = &incoming.payload;
        if adjusted.delta == 0 {
            return Ok(());
        }
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        self.change_units(&mut uow, adjusted.sku, &adjusted.bin_id, adjusted.delta)
            .await?;
        uow.commit().await?;
        tracing::info!(
            bin_id = adjusted.bin_id,
            sku = adjusted.sku,
            delta = adjusted.delta,
            "Bin space corrected to count"
        );
        Ok(())
    }

    /// Within the caller's transaction, add `delta` units of a SKU to a bin (negative to take
    /// them away): volume, weight, the bay's weight and the per-SKU count. Units taken away give
    /// back their share of the space the SKU was stowed with, so a later change to the
    /// product's size can't make the bin drift; units that turn up take the product's current
    /// size. Once the bin's last unit of the SKU has gone, the SKU is dropped from it (which
    /// matters for single-SKU locations such as pallets).
    async fn change_units(
        &self,
        uow: &mut common_outbox::UnitOfWork,
        sku: u64,
        bin_id: &str,
        delta: i64,
    ) -> Result<(), PickError> {
        let Some(bin) = self
            .bins
            .find_one(doc! { "_id": bin_id })
            .session(uow.session())
            .await?
        else {
            tracing::warn!(bin_id, "Stock change in a bin stow doesn't know");
            return Ok(());
        };
        let key = sku.to_string();
        let held = bin.contents.get(&key).copied().unwrap_or(0);
        let recorded = bin.space.get(&key).copied();

        // Only look the product up when the bin can't say how big its units are.
        let current = if delta > 0 || recorded.is_none() {
            let product = self
                .products
                .find_one(doc! { "_id": sku as i64 })
                .session(uow.session())
                .await?
                .ok_or(PickError::UnknownProduct(sku))?;
            let item = Item::from(&product);
            Some(Footprint {
                volume_mm3: item.volume_mm3,
                weight_g: item.weight_g,
            })
        } else {
            None
        };
        let per_unit = |units: i64| {
            let unit = current.unwrap_or_default();
            Footprint {
                volume_mm3: unit.volume_mm3 * units,
                weight_g: unit.weight_g * units,
            }
        };
        let change = if delta > 0 {
            per_unit(delta)
        } else {
            let footprint = recorded.unwrap_or_else(|| per_unit(held));
            let released = footprint.share(-delta, held);
            // Never more than the bin is using: old bins guess at the product's current size.
            Footprint {
                volume_mm3: -released.volume_mm3.min(bin.used_volume_mm3.max(0)),
                weight_g: -released.weight_g.min(bin.used_weight_g.max(0)),
            }
        };

        let left = held + delta;
        let contents = contents_key(sku);
        let space = space_key(sku);
        let update = if left <= 0 {
            if left < 0 {
                tracing::warn!(
                    bin_id,
                    sku,
                    left,
                    "More taken out than stow put in this bin"
                );
            }
            doc! {
                "$inc": {
                    "used_volume_mm3": change.volume_mm3,
                    "used_weight_g": change.weight_g,
                },
                "$pull": { "skus": sku as i64 },
                "$unset": { &contents: "", &space: "" },
            }
        } else {
            let mut inc = doc! {
                "used_volume_mm3": change.volume_mm3,
                "used_weight_g": change.weight_g,
            };
            inc.insert(&contents, delta);
            // Old bins have no record: start one from what's left.
            let mut update = match recorded {
                Some(_) => {
                    inc.insert(format!("{space}.volume_mm3"), change.volume_mm3);
                    inc.insert(format!("{space}.weight_g"), change.weight_g);
                    doc! {}
                }
                None => {
                    let rest = per_unit(left);
                    let used_volume = (bin.used_volume_mm3 + change.volume_mm3).max(0);
                    let used_weight = (bin.used_weight_g + change.weight_g).max(0);
                    doc! { "$set": {
                        format!("{space}.volume_mm3"): rest.volume_mm3.min(used_volume),
                        format!("{space}.weight_g"): rest.weight_g.min(used_weight),
                    } }
                }
            };
            update.insert("$inc", inc);
            if delta > 0 {
                update.insert("$addToSet", doc! { "skus": sku as i64 });
            }
            update
        };
        self.bins
            .update_one(doc! { "_id": bin_id }, update)
            .session(uow.session())
            .await?;

        if bin.spec.bay_max_weight_g.is_some() {
            self.bays
                .update_one(
                    doc! { "_id": &bin.spec.bay_id },
                    doc! { "$inc": { "used_weight_g": change.weight_g } },
                )
                .session(uow.session())
                .await?;
        }
        tracing::debug!(bin_id, sku, delta, left, "Bin contents changed");
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for PickHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;
        let result = match incoming.event_type.as_str() {
            ItemPicked::EVENT_TYPE => self.on_item_picked(&serde_json::from_slice(payload)?).await,
            StockAdjusted::EVENT_TYPE => {
                self.on_stock_adjusted(&serde_json::from_slice(payload)?)
                    .await
            }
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
    use common_events::catalog::{Dimensions, Temperature};

    /// Needs MongoDB running as a replica set (`docker compose up`), for transactions. Uses a
    /// database of its own and drops it. Run with `cargo test -p stow-service -- --ignored`.
    #[tokio::test]
    #[ignore = "needs MongoDB"]
    async fn picks_give_back_the_stowed_space_after_a_product_is_resized() {
        let name = format!(
            "warehouse_test_{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        );
        let db = common_outbox::connect(&name).await.unwrap();
        let outbox = Outbox::new(db.clone());
        let handler = PickHandler::new(outbox.clone());

        // Four units stowed at 100 mm³ and 10 g each...
        let mut bin = crate::model::tests::bin(10_000, 10_000);
        bin.used_volume_mm3 = 400;
        bin.used_weight_g = 40;
        bin.skus = vec![7];
        bin.contents.insert("7".into(), 4);
        let stowed = Footprint {
            volume_mm3: 400,
            weight_g: 40,
        };
        bin.space.insert("7".into(), stowed);
        // ...and the same in a bin from before footprints were recorded.
        let mut old = bin.clone();
        old.id = "OLD".into();
        old.space.clear();
        handler.bins.insert_many([&bin, &old]).await.unwrap();
        // Since then the product has been re-measured at twice the size: 200 mm³, 20 g.
        handler
            .products
            .insert_one(ProductReplica {
                sku: 7,
                version: 2,
                name: "Resized".into(),
                dimensions: Dimensions {
                    length_mm: 10,
                    width_mm: 10,
                    height_mm: 2,
                },
                weight_g: 20,
                temperature: Temperature::Ambient,
                hazmat_class: None,
                fragile: false,
            })
            .await
            .unwrap();

        let pick = |bin_id: &'static str, units: i64| {
            let handler = &handler;
            let outbox = &outbox;
            async move {
                let mut uow = outbox.begin().await.unwrap();
                handler
                    .change_units(&mut uow, 7, bin_id, -units)
                    .await
                    .unwrap();
                uow.commit().await.unwrap();
                handler
                    .bins
                    .find_one(doc! { "_id": bin_id })
                    .await
                    .unwrap()
                    .unwrap()
            }
        };

        let after_one = pick("B", 1).await;
        let after_all = pick("B", 3).await;
        // The old bin can only guess, but never goes below empty.
        let old_after_one = pick("OLD", 1).await;
        let old_after_all = pick("OLD", 3).await;
        db.drop().await.unwrap();

        assert_eq!(
            (after_one.used_volume_mm3, after_one.used_weight_g),
            (300, 30)
        );
        assert_eq!(after_one.space["7"], stowed.share(3, 4));
        assert_eq!((after_all.used_volume_mm3, after_all.used_weight_g), (0, 0));
        assert!(after_all.space.is_empty() && after_all.contents.is_empty());
        assert!(after_all.skus.is_empty());

        assert_eq!(old_after_one.used_volume_mm3, 200);
        assert_eq!(
            old_after_one.space["7"],
            Footprint {
                volume_mm3: 200,
                weight_g: 20
            }
        );
        assert_eq!(
            (old_after_all.used_volume_mm3, old_after_all.used_weight_g),
            (0, 0)
        );
    }
}
