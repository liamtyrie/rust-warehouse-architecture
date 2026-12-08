//! Frees bin space when stock is picked out (`ItemPicked`).
//!
//! Stow owns bin capacity, so it has to hear about stock leaving as well as arriving, or the
//! building only ever fills up.

use async_trait::async_trait;
use common_events::{picking::ItemPicked, DomainEvent, EventEnvelope};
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

    /// One transaction: give back the units' volume and weight to the bin (and its bay), and
    /// once the bin's last unit of the SKU has gone, drop the SKU from it (which matters for
    /// single-SKU locations such as pallets).
    async fn on_item_picked(&self, incoming: &EventEnvelope<ItemPicked>) -> Result<(), PickError> {
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            return Ok(());
        };
        let picked = &incoming.payload;
        let product = self
            .products
            .find_one(doc! { "_id": picked.sku as i64 })
            .session(uow.session())
            .await?
            .ok_or(PickError::UnknownProduct(picked.sku))?;
        let item = Item::from(&product);
        let units = i64::from(picked.quantity);
        let key = contents_key(picked.sku);

        let mut inc = doc! {
            "used_volume_mm3": -item.volume_mm3 * units,
            "used_weight_g": -item.weight_g * units,
        };
        inc.insert(&key, -units);
        let Some(bin) = self
            .bins
            .find_one_and_update(doc! { "_id": &picked.bin_id }, doc! { "$inc": inc })
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
        else {
            tracing::warn!(
                bin_id = picked.bin_id,
                "Picked from a bin stow doesn't know"
            );
            uow.commit().await?;
            return Ok(());
        };

        let left = bin
            .contents
            .get(&picked.sku.to_string())
            .copied()
            .unwrap_or(0);
        if left <= 0 {
            if left < 0 {
                tracing::warn!(
                    bin_id = picked.bin_id,
                    sku = picked.sku,
                    left,
                    "More picked than stow put in this bin"
                );
            }
            self.bins
                .update_one(
                    doc! { "_id": &picked.bin_id },
                    doc! { "$pull": { "skus": picked.sku as i64 }, "$unset": { &key: "" } },
                )
                .session(uow.session())
                .await?;
        }
        if bin.spec.bay_max_weight_g.is_some() {
            self.bays
                .update_one(
                    doc! { "_id": &bin.spec.bay_id },
                    doc! { "$inc": { "used_weight_g": -item.weight_g * units } },
                )
                .session(uow.session())
                .await?;
        }
        uow.commit().await?;

        tracing::debug!(
            bin_id = picked.bin_id,
            sku = picked.sku,
            units,
            left,
            "Bin space freed"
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
        self.on_item_picked(&incoming)
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
