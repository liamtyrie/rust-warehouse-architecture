//! Turns allocated orders into pick tasks.

use async_trait::async_trait;
use common_events::inventory::{OrderAllocated, OrderBackordered};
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
            other => Err(KafkaError::Rejected(format!(
                "unexpected event type {other}"
            ))),
        }
    }
}
