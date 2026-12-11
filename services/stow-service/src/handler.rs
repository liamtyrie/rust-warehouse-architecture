//! Stock waiting to be stowed, and stowing it.
//!
//! Received units arrive in totes (`ItemsReceived` names the tote), and units Problem Solve
//! releases for restow come back in a tote of their own. Each tote waits for a stower, who
//! claims it and empties it one bin at a time: stow suggests a bin for the next units
//! (reserving the space), the stower scans the bin and the item, and only then is the put-away
//! recorded and `ItemStowed` published. Units no bin can take are reported to Problem Solve
//! (`ProblemReported`) when they come up, and the stower takes them there.

use async_trait::async_trait;
use chrono::Utc;
use common_events::problem_solve::{ProblemReported, ProblemResolved, ProblemSource, Resolution};
use common_events::Sku;
use common_events::{inbound::ItemsReceived, stow::ItemStowed, DomainEvent, EventEnvelope};
use common_kafka::MessageHandler;
use common_kafka::{KafkaError, KafkaResult};
use common_outbox::{Outbox, OutboxError, UnitOfWork};
use mongodb::{
    bson::{doc, to_bson, DateTime},
    Collection, IndexModel,
};
use uuid::Uuid;

use crate::bins;
use crate::model::{
    Bay, Bin, Item, ProductReplica, StowTote, StowedItem, Suggestion, ToteItem, ToteProblem,
    ToteSource, ToteStatus,
};

#[derive(Debug, thiserror::Error)]
pub enum StowError {
    #[error(transparent)]
    Outbox(#[from] OutboxError),
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
    /// The catalog event for this SKU hasn't reached us yet. Worth retrying for a while.
    #[error("No product details for sku {0} yet")]
    UnknownProduct(Sku),
}

impl StowError {
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Outbox(e) => e.is_transient(),
            Self::Mongo(e) => OutboxError::from(e.clone()).is_transient(),
            Self::UnknownProduct(_) => false,
        }
    }
}

/// Collections and the outbox, shared by the consumers and the stow station API.
#[derive(Clone)]
pub struct StowHandler {
    outbox: Outbox,
    bins: Collection<Bin>,
    bays: Collection<Bay>,
    products: Collection<ProductReplica>,
    stowed_items: Collection<StowedItem>,
    totes: Collection<StowTote>,
}

impl StowHandler {
    pub fn new(outbox: Outbox) -> Self {
        let db = outbox.database();
        Self {
            bins: db.collection("bins"),
            bays: db.collection("bays"),
            products: db.collection("products"),
            stowed_items: db.collection("stowed_items"),
            totes: db.collection("stow_totes"),
            outbox,
        }
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    pub fn bins(&self) -> &Collection<Bin> {
        &self.bins
    }

    pub fn bays(&self) -> &Collection<Bay> {
        &self.bays
    }

    pub fn products(&self) -> &Collection<ProductReplica> {
        &self.products
    }

    pub fn totes(&self) -> &Collection<StowTote> {
        &self.totes
    }

    pub fn tote_indexes() -> Vec<IndexModel> {
        use mongodb::options::IndexOptions;
        vec![
            // One open trip per physical tote.
            IndexModel::builder()
                .keys(doc! { "tote_id": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! { "open": true })
                        .name("one_open_trip_per_tote".to_string())
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! { "status": 1, "created_at": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "stower_id": 1, "status": 1 })
                .build(),
            IndexModel::builder()
                .keys(doc! { "completed_at": -1 })
                .build(),
        ]
    }

    /// Put units into a tote waiting for stow (opening a new trip if the tote is empty), in the
    /// same transaction as marking the event processed.
    async fn add_to_tote<E>(
        &self,
        incoming: &EventEnvelope<E>,
        tote_id: &str,
        source: ToteSource,
        receipt_id: &str,
        sku: Sku,
        quantity: u32,
    ) -> Result<(), StowError> {
        let Some(mut uow) = self.outbox.begin_for_event(incoming).await? else {
            tracing::info!(
                event_id = incoming.event_id,
                "Already in a tote, skipping duplicate"
            );
            return Ok(());
        };
        let item = ToteItem {
            sku,
            receipt_id: receipt_id.to_string(),
            received: quantity,
            remaining: quantity,
            stowed: 0,
            to_problem_solve: 0,
            correlation_id: incoming.correlation_id.clone(),
            event_id: incoming.event_id.clone(),
        };
        self.totes
            .update_one(
                doc! { "tote_id": tote_id, "open": true },
                doc! {
                    "$push": { "items": to_bson(&item).map_err(mongodb::error::Error::from)? },
                    "$setOnInsert": {
                        "_id": Uuid::new_v4().to_string(),
                        "status": "waiting",
                        "source": to_bson(&source).map_err(mongodb::error::Error::from)?,
                        "stower_id": null,
                        "suggestion": null,
                        "problems": [],
                        "created_at": DateTime::now(),
                        "claimed_at": null,
                        "completed_at": null,
                    },
                },
            )
            .upsert(true)
            .session(uow.session())
            .await?;
        uow.commit().await?;
        tracing::info!(
            tote_id,
            receipt_id,
            %sku,
            quantity,
            ?source,
            "Into a tote for stow"
        );
        Ok(())
    }

    /// Make sure a claimed tote has its next suggestion: reserve a bin for the next units, or,
    /// where no bin can take them, report them to Problem Solve and move on. An empty tote is
    /// finished. Saves the tote in the caller's transaction.
    pub async fn suggest_next(
        &self,
        uow: &mut UnitOfWork,
        mut tote: StowTote,
    ) -> Result<StowTote, StowError> {
        while tote.suggestion.is_none() {
            let Some(index) = tote.items.iter().position(|i| i.remaining > 0) else {
                tote.status = ToteStatus::Done;
                tote.open = false;
                tote.completed_at = Some(DateTime::now());
                break;
            };
            let item = tote.items[index].clone();
            let product = self
                .products
                .find_one(doc! { "_id": item.sku })
                .session(uow.session())
                .await?;
            // Without its catalog record there's no size or weight to choose a bin by. Rather
            // than refuse the tote (which would leave the stower stuck on it), the units go to
            // Problem Solve like anything else that can't be put away.
            let allocation = match &product {
                Some(product) => {
                    bins::allocate(
                        &self.bins,
                        &self.bays,
                        uow.session(),
                        &Item::from(product),
                        item.remaining,
                        1,
                    )
                    .await?
                }
                None => bins::Allocation {
                    placements: Vec::new(),
                    shortfall: Some(bins::Shortfall {
                        units: item.remaining,
                        reason: common_events::problem_solve::ProblemReason::UnknownProduct,
                        detail: "not in stow's catalog: no size or weight to choose a bin".into(),
                    }),
                },
            };

            if let Some((bin_id, quantity)) = allocation.placements.into_iter().next() {
                tote.suggestion = Some(Suggestion {
                    sku: item.sku,
                    receipt_id: item.receipt_id.clone(),
                    bin_id,
                    quantity,
                });
                continue;
            }
            // Nowhere to put them: these units go to Problem Solve instead.
            let shortfall = allocation.shortfall.unwrap_or(bins::Shortfall {
                units: item.remaining,
                reason: common_events::problem_solve::ProblemReason::NoSpace,
                detail: "no bin has space".into(),
            });
            let units = shortfall.units.min(item.remaining).max(1);
            let mut event = EventEnvelope::new(ProblemReported {
                problem_id: Uuid::new_v4().to_string(),
                source: ProblemSource::Stow,
                reason: shortfall.reason,
                detail: shortfall.detail.clone(),
                receipt_id: item.receipt_id.clone(),
                sku: item.sku,
                quantity: units,
                reported_at: Utc::now(),
            });
            event.correlation_id = item.correlation_id.clone();
            event.causation_id = Some(item.event_id.clone());
            uow.publish(&event).await?;
            tracing::warn!(
                tote_id = tote.tote_id,
                sku = %item.sku,
                units,
                reason = ?shortfall.reason,
                "To Problem Solve: {}",
                shortfall.detail
            );
            tote.problems.push(ToteProblem {
                problem_id: event.payload.problem_id.clone(),
                sku: item.sku,
                quantity: units,
                reason: shortfall.reason,
                detail: shortfall.detail,
            });
            let entry = &mut tote.items[index];
            entry.remaining -= units;
            entry.to_problem_solve += units;
        }
        self.totes
            .replace_one(doc! { "_id": &tote.trip_id }, &tote)
            .session(uow.session())
            .await?;
        Ok(tote)
    }

    /// Record the suggested put-away as done: the put-away record, `ItemStowed`, and the tote
    /// moved on to its next suggestion. The caller has checked the stower scanned the right bin
    /// and item.
    pub async fn stow_suggested(
        &self,
        uow: &mut UnitOfWork,
        mut tote: StowTote,
    ) -> Result<StowTote, StowError> {
        let Some(suggestion) = tote.suggestion.take() else {
            return Ok(tote);
        };
        let Some(item) = tote
            .items
            .iter_mut()
            .find(|i| i.receipt_id == suggestion.receipt_id && i.sku == suggestion.sku)
        else {
            return Err(mongodb::error::Error::custom(format!(
                "tote {} has no receipt {} for its suggestion",
                tote.trip_id, suggestion.receipt_id
            ))
            .into());
        };
        let quantity = suggestion.quantity.min(item.remaining);
        item.remaining -= quantity;
        item.stowed += quantity;

        let now = Utc::now();
        let stowed = ItemStowed {
            stow_id: Uuid::new_v4().to_string(),
            receipt_id: suggestion.receipt_id.clone(),
            sku: suggestion.sku,
            quantity,
            bin_id: suggestion.bin_id.clone(),
            stowed_at: now,
        };
        self.stowed_items
            .insert_one(StowedItem {
                stow_id: stowed.stow_id.clone(),
                receipt_id: stowed.receipt_id.clone(),
                sku: stowed.sku,
                quantity,
                bin_id: stowed.bin_id.clone(),
                stowed_at: DateTime::from_millis(now.timestamp_millis()),
                correlation_id: item.correlation_id.clone(),
                stower_id: tote.stower_id.clone(),
                tote_id: Some(tote.tote_id.clone()),
            })
            .session(uow.session())
            .await?;
        let mut event = EventEnvelope::new(stowed);
        event.correlation_id = item.correlation_id.clone();
        event.causation_id = Some(item.event_id.clone());
        uow.publish(&event).await?;
        tracing::info!(
            tote_id = tote.tote_id,
            stower_id = tote.stower_id,
            sku = %suggestion.sku,
            quantity,
            bin_id = suggestion.bin_id,
            "Stowed"
        );
        self.suggest_next(uow, tote).await
    }
}

/// What an opening-stock request put away.
#[derive(Debug, serde::Serialize)]
pub struct OpeningStock {
    pub sku: Sku,
    pub placed: u32,
    pub bins: usize,
    /// Units that couldn't be placed because nothing has room (or nothing can take them).
    pub no_space: u32,
}

impl StowHandler {
    /// Put opening stock straight into bins, as a stock count when a building opens would:
    /// up to `quantity` units into at most 25 bins, each put-away recorded and published as
    /// `ItemStowed` (so inventory books it) in the caller's transaction. Ask again for the rest.
    pub async fn opening_stock(
        &self,
        uow: &mut UnitOfWork,
        sku: Sku,
        quantity: u32,
    ) -> Result<OpeningStock, StowError> {
        let product = self
            .products
            .find_one(doc! { "_id": sku })
            .session(uow.session())
            .await?
            .ok_or(StowError::UnknownProduct(sku))?;
        let allocation = bins::allocate(
            &self.bins,
            &self.bays,
            uow.session(),
            &Item::from(&product),
            quantity,
            25,
        )
        .await?;
        let correlation_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let mut placed = 0;
        for (bin_id, units) in &allocation.placements {
            let stowed = ItemStowed {
                stow_id: Uuid::new_v4().to_string(),
                receipt_id: "OPENING-STOCK".into(),
                sku,
                quantity: *units,
                bin_id: bin_id.clone(),
                stowed_at: now,
            };
            self.stowed_items
                .insert_one(StowedItem {
                    stow_id: stowed.stow_id.clone(),
                    receipt_id: stowed.receipt_id.clone(),
                    sku,
                    quantity: *units,
                    bin_id: bin_id.clone(),
                    stowed_at: DateTime::from_millis(now.timestamp_millis()),
                    correlation_id: correlation_id.clone(),
                    stower_id: Some("OPENING".into()),
                    tote_id: None,
                })
                .session(uow.session())
                .await?;
            let mut event = EventEnvelope::new(stowed);
            event.correlation_id = correlation_id.clone();
            uow.publish(&event).await?;
            placed += units;
        }
        Ok(OpeningStock {
            sku,
            placed,
            bins: allocation.placements.len(),
            no_space: allocation.shortfall.map_or(0, |s| s.units),
        })
    }
}

/// The tote a receipt went into. Receipts from before totes were tracked each get their own.
fn tote_for(received: &ItemsReceived) -> String {
    match &received.tote_id {
        Some(tote) if !tote.trim().is_empty() => tote.trim().to_uppercase(),
        _ => format!(
            "RCV-{}",
            received
                .receipt_id
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(8)
                .collect::<String>()
                .to_uppercase()
        ),
    }
}

#[async_trait]
impl MessageHandler for StowHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ItemsReceived> = serde_json::from_slice(payload)?;

        if incoming.event_type != ItemsReceived::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        let received = &incoming.payload;
        if received.quantity == 0 {
            return Err(KafkaError::Rejected("received quantity is zero".into()));
        }
        self.add_to_tote(
            &incoming,
            &tote_for(received),
            ToteSource::Receive,
            &received.receipt_id,
            received.sku,
            received.quantity,
        )
        .await
        .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}

/// Reacts to `ProblemResolved`: a "restow" decision sends the units back to stow, in a tote
/// of their own. Other resolutions mean the stock leaves the building, which isn't stow's
/// business.
pub struct RestowHandler(pub StowHandler);

#[async_trait]
impl MessageHandler for RestowHandler {
    async fn handle(&self, _key: &[u8], payload: &[u8]) -> KafkaResult<()> {
        let incoming: EventEnvelope<ProblemResolved> = serde_json::from_slice(payload)?;
        if incoming.event_type != ProblemResolved::EVENT_TYPE {
            return Err(KafkaError::Rejected(format!(
                "unexpected event type {}",
                incoming.event_type
            )));
        }
        let resolved = &incoming.payload;
        if resolved.resolution != Resolution::Restow || resolved.quantity == 0 {
            return Ok(());
        }
        let tote_id = format!(
            "PS-{}",
            resolved
                .problem_id
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(8)
                .collect::<String>()
                .to_uppercase()
        );
        self.0
            .add_to_tote(
                &incoming,
                &tote_id,
                ToteSource::Restow,
                &resolved.receipt_id,
                resolved.sku,
                resolved.quantity,
            )
            .await
            .map_err(|e| KafkaError::Handler(e.to_string()))
    }
}
