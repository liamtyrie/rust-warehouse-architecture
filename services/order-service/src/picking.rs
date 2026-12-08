//! Follows picking (`OrderPickingStarted`, `OrderPicked`) into the order's status.

use async_trait::async_trait;
use common_events::picking::{OrderPicked, OrderPickingStarted};
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use mongodb::bson::{doc, DateTime};
use mongodb::Collection;

use crate::model::{advance_to, Order};

pub struct PickingHandler {
    orders: Collection<Order>,
}

impl PickingHandler {
    pub fn new(orders: Collection<Order>) -> Self {
        Self { orders }
    }
}

#[async_trait]
impl MessageHandler for PickingHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;
        // As with allocation, the details are always recorded and the status only moves
        // forwards: picking can overtake the allocation event, which is on another topic.
        let (order_id, filter, update) = match incoming.event_type.as_str() {
            OrderPickingStarted::EVENT_TYPE => {
                let e: OrderPickingStarted = serde_json::from_value(incoming.payload)?;
                (
                    e.order_id.clone(),
                    doc! { "_id": &e.order_id },
                    vec![doc! { "$set": {
                        "status": advance_to("picking"),
                        "picker_id": { "$literal": &e.picker_id },
                        "tote_id": { "$literal": &e.tote_id },
                        "totes": { "$setUnion": [{ "$ifNull": ["$totes", []] }, [{ "$literal": &e.tote_id }]] },
                        "updated_at": DateTime::now(),
                    } }],
                )
            }
            OrderPicked::EVENT_TYPE => {
                let e: OrderPicked = serde_json::from_value(incoming.payload)?;
                (
                    e.order_id.clone(),
                    doc! { "_id": &e.order_id },
                    vec![doc! { "$set": {
                        "status": advance_to("picked"),
                        "picker_id": { "$literal": &e.picker_id },
                        "tote_id": { "$literal": &e.tote_id },
                        "totes": { "$setUnion": [
                            { "$ifNull": ["$totes", []] },
                            { "$literal": &e.totes },
                            [{ "$literal": &e.tote_id }],
                        ] },
                        "picked_at": DateTime::from_millis(e.picked_at.timestamp_millis()),
                        "updated_at": DateTime::now(),
                    } }],
                )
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
            .map_err(|e| KafkaError::Handler(e.to_string()))?;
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
