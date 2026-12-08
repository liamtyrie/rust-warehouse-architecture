//! Turns allocated orders, and replacements for short picks, into pick tasks.

use async_trait::async_trait;
use common_events::inventory::{
    OrderAllocated, OrderBackordered, ReplacementAllocated, ReplacementBackordered,
};
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use common_outbox::Outbox;
use mongodb::bson::{doc, DateTime};
use mongodb::Collection;

use crate::model::{OrderStatus, PickOrder, PickTask, TaskStatus};
use crate::path::PickPath;

pub struct AllocationIntake {
    outbox: Outbox,
    path: PickPath,
    tasks: Collection<PickTask>,
    orders: Collection<PickOrder>,
}

impl AllocationIntake {
    pub fn new(outbox: Outbox, path: PickPath) -> Self {
        let db = outbox.database();
        Self {
            tasks: db.collection("pick_tasks"),
            orders: db.collection("pick_orders"),
            path,
            outbox,
        }
    }

    async fn on_allocated(&self, incoming: &EventEnvelope<OrderAllocated>) -> Result<(), String> {
        let order = &incoming.payload;
        let Some(mut uow) = self
            .outbox
            .begin_for_event(incoming)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if self
            .orders
            .find_one(doc! { "_id": &order.order_id })
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            uow.abort().await;
            return Ok(());
        }

        let tasks: Vec<PickTask> = order
            .lines
            .iter()
            .flat_map(|line| {
                line.bins.iter().map(move |bin| PickTask {
                    task_id: format!("{}:{}:{}", order.order_id, line.sku, bin.bin_id),
                    order_id: order.order_id.clone(),
                    sku: line.sku,
                    bin_id: bin.bin_id.clone(),
                    quantity: bin.quantity,
                    status: TaskStatus::Pending,
                    sequence: self.path.sequence(&bin.bin_id),
                    pick_list_id: None,
                    tote_id: None,
                    picker_id: None,
                    picked_at: None,
                    found: None,
                    replacement_id: None,
                })
            })
            .filter(|t| t.quantity > 0)
            .collect();
        if tasks.is_empty() {
            uow.abort().await;
            return Err(format!("order {} was allocated nothing", order.order_id));
        }
        for t in tasks.iter().filter(|t| t.sequence == i64::MAX) {
            tracing::warn!(
                bin_id = t.bin_id,
                "Bin isn't in the layout; picking it last"
            );
        }

        let units = tasks.iter().map(|t| t.quantity).sum();
        let count = tasks.len() as u32;
        self.tasks
            .insert_many(tasks)
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?;
        self.orders
            .insert_one(PickOrder {
                order_id: order.order_id.clone(),
                status: OrderStatus::Waiting,
                tasks: count,
                tasks_picked: 0,
                units,
                units_picked: 0,
                units_short: 0,
                pending_replacements: 0,
                awaiting_stock: false,
                totes: Vec::new(),
                allocated_at: DateTime::from_millis(order.allocated_at.timestamp_millis()),
                correlation_id: incoming.correlation_id.clone(),
                allocated_event_id: incoming.event_id.clone(),
                pick_list_id: None,
                tote_id: None,
                picker_id: None,
                picked_at: None,
            })
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?;
        uow.commit().await.map_err(|e| e.to_string())?;
        tracing::info!(
            order_id = order.order_id,
            tasks = count,
            units,
            "Ready to pick"
        );
        Ok(())
    }
}

impl AllocationIntake {
    /// Units that were short have been reserved in other bins: add tasks for them. The order
    /// goes back in the queue (if it isn't still on a list), to be picked into another tote.
    async fn on_replacement(
        &self,
        incoming: &EventEnvelope<ReplacementAllocated>,
    ) -> Result<(), String> {
        let replacement = &incoming.payload;
        let Some(mut uow) = self
            .outbox
            .begin_for_event(incoming)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        let Some(order) = self
            .orders
            .find_one(doc! { "_id": &replacement.order_id })
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?
        else {
            uow.abort().await;
            tracing::warn!(
                order_id = replacement.order_id,
                "Replacement for an unknown order"
            );
            return Ok(());
        };

        let tasks: Vec<PickTask> = replacement
            .bins
            .iter()
            .filter(|b| b.quantity > 0)
            .map(|bin| PickTask {
                task_id: format!("{}:{}", replacement.replacement_id, bin.bin_id),
                order_id: replacement.order_id.clone(),
                sku: replacement.sku,
                bin_id: bin.bin_id.clone(),
                quantity: bin.quantity,
                status: TaskStatus::Pending,
                sequence: self.path.sequence(&bin.bin_id),
                pick_list_id: None,
                tote_id: None,
                picker_id: None,
                picked_at: None,
                found: None,
                replacement_id: Some(replacement.replacement_id.clone()),
            })
            .collect();
        let units: u32 = tasks.iter().map(|t| t.quantity).sum();
        let count = tasks.len() as u32;
        if count > 0 {
            self.tasks
                .insert_many(tasks)
                .session(uow.session())
                .await
                .map_err(|e| e.to_string())?;
        }
        // Still on a list: it goes back to waiting when that list's part of it is done.
        let status = match order.status {
            OrderStatus::Short => OrderStatus::Waiting,
            other => other,
        };
        self.orders
            .update_one(
                doc! { "_id": &order.order_id },
                doc! {
                    "$inc": {
                        "tasks": i64::from(count),
                        "units": i64::from(units),
                        "pending_replacements": -1_i64,
                    },
                    "$set": {
                        "status": mongodb::bson::to_bson(&status).map_err(|e| e.to_string())?,
                        "awaiting_stock": false,
                    },
                },
            )
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?;
        uow.commit().await.map_err(|e| e.to_string())?;
        tracing::info!(
            order_id = order.order_id,
            replacement_id = replacement.replacement_id,
            tasks = count,
            units,
            "Replacement ready to pick"
        );
        Ok(())
    }

    /// No stock for a replacement yet: note it, so the order shows as waiting for stock.
    async fn on_replacement_backordered(&self, order_id: &str) -> Result<(), String> {
        self.orders
            .update_one(
                doc! { "_id": order_id, "pending_replacements": { "$gt": 0 } },
                doc! { "$set": { "awaiting_stock": true } },
            )
            .await
            .map_err(|e| e.to_string())?;
        tracing::info!(order_id, "Replacement waiting for stock");
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for AllocationIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<serde_json::Value> = serde_json::from_slice(payload)?;
        match incoming.event_type.as_str() {
            OrderAllocated::EVENT_TYPE => {
                let typed: EventEnvelope<OrderAllocated> = serde_json::from_slice(payload)?;
                self.on_allocated(&typed).await.map_err(KafkaError::Handler)
            }
            // Nothing to pick until it's allocated.
            OrderBackordered::EVENT_TYPE => Ok(()),
            ReplacementAllocated::EVENT_TYPE => {
                let typed: EventEnvelope<ReplacementAllocated> = serde_json::from_slice(payload)?;
                self.on_replacement(&typed)
                    .await
                    .map_err(KafkaError::Handler)
            }
            ReplacementBackordered::EVENT_TYPE => {
                let typed: EventEnvelope<ReplacementBackordered> = serde_json::from_slice(payload)?;
                self.on_replacement_backordered(&typed.payload.order_id)
                    .await
                    .map_err(KafkaError::Handler)
            }
            other => Err(KafkaError::Rejected(format!(
                "unexpected event type {other}"
            ))),
        }
    }
}
