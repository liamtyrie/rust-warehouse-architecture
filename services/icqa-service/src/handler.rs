//! Consumers: short picks raise counts; inventory's adjustments record each count's variance.

use async_trait::async_trait;
use chrono::Utc;
use common_events::icqa::{CountReason, CountRequested};
use common_events::inventory::StockAdjusted;
use common_events::picking::PickShorted;
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use common_outbox::Outbox;
use mongodb::bson::{doc, DateTime};
use mongodb::Collection;

use crate::model::{CountStatus, CountTask};

pub fn count_id() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("CC-{}", &id[..8])
}

/// A short pick means the books and the shelf disagree: count the bin. A short in a bin + SKU
/// that already has a count waiting joins that count rather than raising another.
pub struct ShortIntake {
    outbox: Outbox,
    counts: Collection<CountTask>,
}

impl ShortIntake {
    pub fn new(outbox: Outbox) -> Self {
        Self {
            counts: outbox.database().collection("counts"),
            outbox,
        }
    }

    async fn on_pick_shorted(&self, incoming: &EventEnvelope<PickShorted>) -> Result<(), String> {
        let short = &incoming.payload;
        let Some(mut uow) = self
            .outbox
            .begin_for_event(incoming)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        let joined = self
            .counts
            .update_one(
                doc! { "bin_id": &short.bin_id, "sku": short.sku as i64, "open": true },
                doc! { "$inc": { "shorts": 1, "units_short": i64::from(short.missing()) } },
            )
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?;
        if joined.matched_count > 0 {
            uow.commit().await.map_err(|e| e.to_string())?;
            tracing::info!(
                bin_id = short.bin_id,
                sku = short.sku,
                "Short joined an open count"
            );
            return Ok(());
        }

        let now = Utc::now();
        let task = CountTask {
            count_id: count_id(),
            sku: short.sku,
            bin_id: short.bin_id.clone(),
            reason: CountReason::ShortPick,
            status: CountStatus::Open,
            open: Some(true),
            shorts: 1,
            units_short: short.missing(),
            created_at: DateTime::from_millis(now.timestamp_millis()),
            correlation_id: incoming.correlation_id.clone(),
            raised_by_event_id: incoming.event_id.clone(),
            counter_id: None,
            assigned_at: None,
            counted: None,
            counted_at: None,
            books_before: None,
            variance: None,
            adjusted_at: None,
        };
        // A concurrent short for the same bin + SKU trips the unique index; the transaction is
        // retried and joins the count this one created.
        self.counts
            .insert_one(&task)
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?;
        uow.publish(&EventEnvelope::caused_by(
            CountRequested {
                count_id: task.count_id.clone(),
                sku: task.sku,
                bin_id: task.bin_id.clone(),
                reason: CountReason::ShortPick,
                requested_at: now,
            },
            incoming,
        ))
        .await
        .map_err(|e| e.to_string())?;
        uow.commit().await.map_err(|e| e.to_string())?;
        tracing::info!(
            count_id = task.count_id,
            bin_id = task.bin_id,
            sku = task.sku,
            "Count raised"
        );
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for ShortIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<PickShorted> = serde_json::from_slice(payload)?;
        if incoming.event_type != PickShorted::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        self.on_pick_shorted(&incoming)
            .await
            .map_err(KafkaError::Handler)
    }
}

/// Inventory applied a count: record what the books said and the correction made.
pub struct AdjustmentIntake {
    counts: Collection<CountTask>,
}

impl AdjustmentIntake {
    pub fn new(outbox: &Outbox) -> Self {
        Self {
            counts: outbox.database().collection("counts"),
        }
    }
}

#[async_trait]
impl MessageHandler for AdjustmentIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<StockAdjusted> = serde_json::from_slice(payload)?;
        if incoming.event_type != StockAdjusted::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        let adjusted = &incoming.payload;
        // Setting the same values again is harmless, so redeliveries need no inbox.
        self.counts
            .update_one(
                doc! { "_id": &adjusted.count_id },
                doc! { "$set": {
                    "books_before": adjusted.books_before,
                    "variance": adjusted.delta,
                    "adjusted_at": DateTime::from_millis(adjusted.adjusted_at.timestamp_millis()),
                } },
            )
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))?;
        tracing::info!(
            count_id = adjusted.count_id,
            variance = adjusted.delta,
            "Count applied by inventory"
        );
        Ok(())
    }
}
