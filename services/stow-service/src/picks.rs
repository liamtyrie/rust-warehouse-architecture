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
use mongodb::options::ReturnDocument;
use mongodb::Collection;

use crate::bins::contents_key;
use crate::model::{Bay, Bin, Item, ProductReplica};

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
    /// them away): volume, weight, the bay's weight and the per-SKU count. Once the bin's last
    /// unit of the SKU has gone, the SKU is dropped from it (which matters for single-SKU
    /// locations such as pallets); if units turn up, it's added.
    async fn change_units(
        &self,
        uow: &mut common_outbox::UnitOfWork,
        sku: u64,
        bin_id: &str,
        delta: i64,
    ) -> Result<(), PickError> {
        let product = self
            .products
            .find_one(doc! { "_id": sku as i64 })
            .session(uow.session())
            .await?
            .ok_or(PickError::UnknownProduct(sku))?;
        let item = Item::from(&product);
        let key = contents_key(sku);

        let mut inc = doc! {
            "used_volume_mm3": item.volume_mm3 * delta,
            "used_weight_g": item.weight_g * delta,
        };
        inc.insert(&key, delta);
        let mut update = doc! { "$inc": inc };
        if delta > 0 {
            update.insert("$addToSet", doc! { "skus": sku as i64 });
        }
        let Some(bin) = self
            .bins
            .find_one_and_update(doc! { "_id": bin_id }, update)
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
        else {
            tracing::warn!(bin_id, "Stock change in a bin stow doesn't know");
            return Ok(());
        };

        let left = bin.contents.get(&sku.to_string()).copied().unwrap_or(0);
        if left <= 0 {
            if left < 0 {
                tracing::warn!(
                    bin_id,
                    sku,
                    left,
                    "More taken out than stow put in this bin"
                );
            }
            self.bins
                .update_one(
                    doc! { "_id": bin_id },
                    doc! { "$pull": { "skus": sku as i64 }, "$unset": { &key: "" } },
                )
                .session(uow.session())
                .await?;
        }
        if bin.spec.bay_max_weight_g.is_some() {
            self.bays
                .update_one(
                    doc! { "_id": &bin.spec.bay_id },
                    doc! { "$inc": { "used_weight_g": item.weight_g * delta } },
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
