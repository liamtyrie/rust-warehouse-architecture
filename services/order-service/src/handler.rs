//! Applies inventory's answer (`OrderAllocated` / `OrderBackordered`, and replacements for short
//! picks) to the order.

use async_trait::async_trait;
use common_events::inventory::{
    OrderAllocated, OrderBackordered, ReplacementAllocated, ReplacementBackordered,
};
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use mongodb::bson::{doc, to_bson, Bson, DateTime};
use mongodb::Collection;

use crate::model::{advance_to, Order, OrderReplacement, ReplacementStatus};

/// Records a replacement on the order under its id. Both of a replacement's events are on this
/// topic with the order's key, so they arrive in order and the later one wins.
fn set_replacement(
    order_id: &str,
    replacement_id: &str,
    replacement: OrderReplacement,
) -> KafkaResult<(
    String,
    mongodb::bson::Document,
    Vec<mongodb::bson::Document>,
)> {
    let value = to_bson(&replacement).map_err(handler_error)?;
    Ok((
        order_id.to_string(),
        doc! { "_id": order_id },
        vec![doc! { "$set": {
            format!("replacements.{replacement_id}"): { "$literal": value },
            "updated_at": DateTime::now(),
        } }],
    ))
}

pub struct AllocationHandler {
    orders: Collection<Order>,
}

impl AllocationHandler {
    pub fn new(orders: Collection<Order>) -> Self {
        Self { orders }
    }
}

fn handler_error(e: impl std::fmt::Display) -> KafkaError {
    KafkaError::Handler(e.to_string())
}

#[async_trait]
impl MessageHandler for AllocationHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        // Both events share the topic (so they stay in order per order id): read the type first.
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;

        // Updates only move an order forwards, so redeliveries are harmless (no inbox needed).
        // Allocation always records where the stock is, even if picking got here first.
        let (order_id, filter, update) = match incoming.event_type.as_str() {
            OrderBackordered::EVENT_TYPE => {
                let e: OrderBackordered = serde_json::from_value(incoming.payload)?;
                (
                    e.order_id.clone(),
                    doc! { "_id": &e.order_id, "status": "placed" },
                    vec![doc! { "$set": {
                        "status": "backordered",
                        "shortages": { "$literal": to_bson(&e.shortages).map_err(handler_error)? },
                        "updated_at": DateTime::now(),
                    } }],
                )
            }
            OrderAllocated::EVENT_TYPE => {
                let e: OrderAllocated = serde_json::from_value(incoming.payload)?;
                (
                    e.order_id.clone(),
                    doc! { "_id": &e.order_id },
                    vec![doc! { "$set": {
                        "status": advance_to("allocated"),
                        "allocation": { "$literal": to_bson(&e.lines).map_err(handler_error)? },
                        "allocated_at": DateTime::from_millis(e.allocated_at.timestamp_millis()),
                        "shortages": Bson::Null,
                        "updated_at": DateTime::now(),
                    } }],
                )
            }
            ReplacementAllocated::EVENT_TYPE => {
                let e: ReplacementAllocated = serde_json::from_value(incoming.payload)?;
                set_replacement(
                    &e.order_id,
                    &e.replacement_id,
                    OrderReplacement {
                        sku: e.sku,
                        quantity: e.quantity,
                        status: ReplacementStatus::Allocated,
                        bins: Some(e.bins),
                        updated_at: DateTime::from_millis(e.allocated_at.timestamp_millis()),
                    },
                )?
            }
            ReplacementBackordered::EVENT_TYPE => {
                let e: ReplacementBackordered = serde_json::from_value(incoming.payload)?;
                set_replacement(
                    &e.order_id,
                    &e.replacement_id,
                    OrderReplacement {
                        sku: e.sku,
                        quantity: e.quantity,
                        status: ReplacementStatus::Backordered,
                        bins: None,
                        updated_at: DateTime::from_millis(e.backordered_at.timestamp_millis()),
                    },
                )?
            }
            other => {
                return Err(KafkaError::Rejected(format!(
                    "unexpected event type {other}"
                )))
            }
        };

        let result = self
            .orders
            .update_one(filter, update)
            .await
            .map_err(handler_error)?;
        if result.matched_count == 0 {
            tracing::debug!(
                order_id,
                event_type = incoming.event_type,
                "No such order, ignored"
            );
        } else {
            tracing::info!(order_id, event_type = incoming.event_type, "Order updated");
        }
        Ok(())
    }
}
