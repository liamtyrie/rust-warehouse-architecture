//! Follows pack (`OrderPacked`) and ship (`OrderShipped`) into the order. Registered for both
//! topics; as elsewhere, details are always recorded and the status only moves forwards.

use async_trait::async_trait;
use common_events::packing::OrderPacked;
use common_events::shipping::OrderShipped;
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use mongodb::bson::{doc, to_bson, DateTime};
use mongodb::Collection;

use crate::model::{advance_to, Order, OrderPackage};

pub struct OutboundHandler {
    orders: Collection<Order>,
}

impl OutboundHandler {
    pub fn new(orders: Collection<Order>) -> Self {
        Self { orders }
    }
}

fn handler_error(e: impl std::fmt::Display) -> KafkaError {
    KafkaError::Handler(e.to_string())
}

fn millis(at: chrono::DateTime<chrono::Utc>) -> DateTime {
    DateTime::from_millis(at.timestamp_millis())
}

#[async_trait]
impl MessageHandler for OutboundHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;
        let (order_id, update) = match incoming.event_type.as_str() {
            OrderPacked::EVENT_TYPE => {
                let e: OrderPacked = serde_json::from_value(incoming.payload)?;
                // Shipping may have got here first and set trailers: keep them.
                let packages: Vec<OrderPackage> = e
                    .packages
                    .iter()
                    .map(|p| OrderPackage {
                        package_id: p.package_id.clone(),
                        carton: p.carton.clone(),
                        carrier: p.carrier,
                        tracking_number: p.tracking_number.clone(),
                        weight_g: p.weight_g,
                        trailer_id: None,
                    })
                    .collect();
                (
                    e.order_id.clone(),
                    doc! { "$set": {
                        "status": advance_to("packed"),
                        "packer_id": { "$literal": &e.packer_id },
                        "packed_at": millis(e.packed_at),
                        "packages": { "$cond": [
                            { "$gt": [{ "$size": { "$ifNull": ["$packages", []] } }, 0] },
                            "$packages",
                            { "$literal": to_bson(&packages).map_err(handler_error)? },
                        ] },
                        "updated_at": DateTime::now(),
                    } },
                )
            }
            OrderShipped::EVENT_TYPE => {
                let e: OrderShipped = serde_json::from_value(incoming.payload)?;
                // The shipped list is complete (it carries tracking numbers too), so it
                // replaces whatever pack recorded.
                let packages: Vec<OrderPackage> = e
                    .packages
                    .iter()
                    .map(|p| OrderPackage {
                        package_id: p.package_id.clone(),
                        carton: String::new(),
                        carrier: p.carrier,
                        tracking_number: p.tracking_number.clone(),
                        weight_g: 0,
                        trailer_id: Some(p.trailer_id.clone()),
                    })
                    .collect();
                (
                    e.order_id.clone(),
                    doc! { "$set": {
                        "status": advance_to("shipped"),
                        "shipped_at": millis(e.shipped_at),
                        "packages": { "$map": {
                            "input": { "$literal": to_bson(&packages).map_err(handler_error)? },
                            "as": "shipped",
                            "in": { "$mergeObjects": [
                                "$$shipped",
                                // Carton and weight from pack, if it got here first.
                                { "$let": {
                                    "vars": { "packed": { "$first": { "$filter": {
                                        "input": { "$ifNull": ["$packages", []] },
                                        "cond": { "$eq": ["$$this.package_id", "$$shipped.package_id"] },
                                    } } } },
                                    "in": { "$cond": [
                                        { "$ifNull": ["$$packed", false] },
                                        { "carton": "$$packed.carton", "weight_g": "$$packed.weight_g" },
                                        {},
                                    ] },
                                } },
                            ] },
                        } },
                        "updated_at": DateTime::now(),
                    } },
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
            .update_one(doc! { "_id": &order_id }, vec![update])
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
