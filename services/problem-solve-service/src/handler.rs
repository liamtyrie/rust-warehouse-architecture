use async_trait::async_trait;
use common_events::problem_solve::ProblemReported;
use common_events::{DomainEvent, EventEnvelope};
use common_kafka::{KafkaError, KafkaResult, MessageHandler};
use common_outbox::Outbox;
use mongodb::bson::DateTime;
use mongodb::Collection;

use crate::model::{Case, CaseStatus};

/// Opens a case for every `ProblemReported`.
pub struct CaseIntake {
    outbox: Outbox,
    cases: Collection<Case>,
}

impl CaseIntake {
    pub fn new(outbox: Outbox) -> Self {
        Self {
            cases: outbox.database().collection("cases"),
            outbox,
        }
    }

    async fn open(&self, incoming: &EventEnvelope<ProblemReported>) -> Result<(), String> {
        let Some(mut uow) = self
            .outbox
            .begin_for_event(incoming)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        let p = &incoming.payload;
        self.cases
            .insert_one(Case {
                problem_id: p.problem_id.clone(),
                status: CaseStatus::Open,
                source: p.source,
                reason: p.reason,
                detail: p.detail.clone(),
                receipt_id: p.receipt_id.clone(),
                sku: p.sku,
                quantity: p.quantity,
                reported_at: DateTime::from_millis(p.reported_at.timestamp_millis()),
                reported_event_id: incoming.event_id.clone(),
                correlation_id: incoming.correlation_id.clone(),
                resolution: None,
                notes: None,
                resolved_at: None,
                split_from: None,
            })
            .session(uow.session())
            .await
            .map_err(|e| e.to_string())?;
        uow.commit().await.map_err(|e| e.to_string())?;
        tracing::info!(
            problem_id = p.problem_id,
            sku = %p.sku,
            quantity = p.quantity,
            reason = ?p.reason,
            source = ?p.source,
            "Case opened"
        );
        Ok(())
    }
}

#[async_trait]
impl MessageHandler for CaseIntake {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ProblemReported> = serde_json::from_slice(payload)?;
        if incoming.event_type != ProblemReported::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        self.open(&incoming).await.map_err(KafkaError::Handler)
    }
}
