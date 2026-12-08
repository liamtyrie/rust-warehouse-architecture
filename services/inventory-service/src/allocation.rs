//! Allocation: reserving stock for orders.
//!
//! Inventory is the system of record for what's where, so it decides whether an order can be
//! fulfilled and from which bins. Reservations are all-or-nothing per order: either every line is
//! reserved (`OrderAllocated`, with bins) or nothing is (`OrderBackordered`). A backordered
//! order is kept as a pending request and retried, oldest first, when stock for one of its SKUs
//! is stowed.
//!
//! Units that turn out to be missing at pick (a short pick) are re-reserved for the order in
//! other bins: a *replacement*. If there's no stock, the replacement waits and is retried with
//! the backorders, ahead of them, since its order is already half picked.
//!
//! Bins on hold for a count, and the bin a short came from, are never allocated from.
//!
//! Everything runs inside the caller's transaction. Two allocations racing for the same stock
//! touch the same `sku_stock` document, so one gets a write conflict and is retried: stock is
//! never promised twice.

use std::collections::BTreeMap;

use chrono::Utc;
use common_events::inventory::{
    AllocatedLine, BinAllocation, OrderAllocated, OrderBackordered, ReplacementAllocated,
    ReplacementBackordered, Shortage,
};
use common_events::orders::{OrderLine, OrderPlaced};
use common_events::picking::PickShorted;
use common_events::EventEnvelope;
use common_outbox::{OutboxError, UnitOfWork};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, from_document, to_bson, DateTime, Document};
use mongodb::{ClientSession, Collection};
use serde::{Deserialize, Serialize};

use crate::model::SkuStock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Backordered: waiting for stock.
    Pending,
    Allocated,
}

/// Inventory's record of an order it has been asked to allocate. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllocationRequest {
    #[serde(rename = "_id")]
    pub order_id: String,
    pub status: RequestStatus,
    pub lines: Vec<OrderLine>,
    pub placed_at: DateTime,
    pub correlation_id: String,
    pub allocated_at: Option<DateTime>,
    /// Where each line was reserved, once allocated. Picking will work from this.
    #[serde(default)]
    pub allocation: Option<Vec<AllocatedLine>>,
}

/// Units short at pick, to be reserved again for their order. `_id` is the short's id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Replacement {
    #[serde(rename = "_id")]
    pub replacement_id: String,
    pub order_id: String,
    pub sku: u64,
    pub quantity: u32,
    pub status: RequestStatus,
    /// The bin the units were missing from.
    pub short_bin_id: String,
    pub requested_at: DateTime,
    pub correlation_id: String,
    pub allocated_at: Option<DateTime>,
    pub bins: Option<Vec<BinAllocation>>,
}

pub enum Outcome {
    Allocated(Vec<AllocatedLine>),
    Short(Vec<Shortage>),
}

#[derive(Debug, thiserror::Error)]
pub enum AllocationError {
    #[error(transparent)]
    Outbox(#[from] OutboxError),
    #[error("BSON error: {0}")]
    Bson(#[from] mongodb::bson::ser::Error),
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
}

/// One line per SKU, quantities summed.
pub fn merge_lines(lines: &[OrderLine]) -> Vec<OrderLine> {
    let mut merged: BTreeMap<u64, u32> = BTreeMap::new();
    for line in lines {
        *merged.entry(line.sku).or_default() += line.quantity;
    }
    merged
        .into_iter()
        .filter(|(_, quantity)| *quantity > 0)
        .map(|(sku, quantity)| OrderLine { sku, quantity })
        .collect()
}

#[derive(Clone)]
pub struct Allocator {
    sku_stock: Collection<SkuStock>,
    bin_stock: Collection<Document>,
}

/// A bin with stock of a SKU free to reserve.
#[derive(Deserialize)]
struct Candidate {
    #[serde(rename = "_id")]
    id: String,
    bin_id: String,
    available: i64,
}

impl Allocator {
    pub fn new(db: &mongodb::Database) -> Self {
        Self {
            sku_stock: db.collection("sku_stock"),
            bin_stock: db.collection("bin_stock"),
        }
    }

    /// Reserve every line, or nothing. Checks all lines before changing anything, so a
    /// shortfall leaves the transaction untouched. Never reserves in `exclude` or in bins on
    /// hold.
    pub async fn try_allocate(
        &self,
        session: &mut ClientSession,
        lines: &[OrderLine],
        exclude: &[String],
    ) -> Result<Outcome, AllocationError> {
        let mut shortages = Vec::new();
        let mut plans = Vec::with_capacity(lines.len());
        for line in lines {
            let candidates = self.candidates(session, line.sku, exclude).await?;
            let available: i64 = candidates.iter().map(|c| c.available).sum();
            if available < i64::from(line.quantity) {
                shortages.push(Shortage {
                    sku: line.sku,
                    requested: line.quantity,
                    available,
                });
            }
            plans.push(candidates);
        }
        if !shortages.is_empty() {
            return Ok(Outcome::Short(shortages));
        }

        let mut allocated = Vec::with_capacity(lines.len());
        for (line, candidates) in lines.iter().zip(plans) {
            let bins = self.reserve_bins(session, line, candidates).await?;
            // Every allocation of this SKU writes here, so two racing for the same stock
            // conflict and one is retried.
            self.sku_stock
                .update_one(
                    doc! { "_id": line.sku as i64 },
                    doc! { "$inc": { "reserved": i64::from(line.quantity) } },
                )
                .session(&mut *session)
                .await?;
            allocated.push(AllocatedLine {
                sku: line.sku,
                quantity: line.quantity,
                bins,
            });
        }
        Ok(Outcome::Allocated(allocated))
    }

    /// Bins with stock of `sku` free to reserve, fullest first, so an order is picked from as
    /// few locations as possible.
    async fn candidates(
        &self,
        session: &mut ClientSession,
        sku: u64,
        exclude: &[String],
    ) -> Result<Vec<Candidate>, AllocationError> {
        let mut cursor = self
            .bin_stock
            .aggregate([
                doc! { "$match": {
                    "sku": sku as i64,
                    "bin_id": { "$nin": exclude },
                    "holds": { "$not": { "$gt": 0 } },
                } },
                doc! { "$addFields": {
                    "available": { "$subtract": ["$on_hand", { "$ifNull": ["$reserved", 0] }] }
                } },
                doc! { "$match": { "available": { "$gt": 0 } } },
                doc! { "$sort": { "available": -1, "_id": 1 } },
            ])
            .session(&mut *session)
            .await?;
        let mut found = Vec::new();
        while let Some(document) = cursor.next(&mut *session).await.transpose()? {
            found.push(from_document(document).map_err(mongodb::error::Error::from)?);
        }
        Ok(found)
    }

    async fn reserve_bins(
        &self,
        session: &mut ClientSession,
        line: &OrderLine,
        candidates: Vec<Candidate>,
    ) -> Result<Vec<BinAllocation>, AllocationError> {
        let mut remaining = i64::from(line.quantity);
        let mut bins = Vec::new();
        for candidate in candidates {
            if remaining == 0 {
                break;
            }
            let take = remaining.min(candidate.available);
            self.bin_stock
                .update_one(
                    doc! { "_id": &candidate.id },
                    doc! { "$inc": { "reserved": take } },
                )
                .session(&mut *session)
                .await?;
            bins.push(BinAllocation {
                bin_id: candidate.bin_id,
                quantity: take as u32,
            });
            remaining -= take;
        }
        Ok(bins)
    }
}

/// How many backorders for a SKU are retried each time it's restocked. Oldest first; the rest
/// wait for the next delivery.
const RETRY_BATCH: i64 = 25;

/// Allocation requests: new orders, and backorders waiting for stock.
#[derive(Clone)]
pub struct Allocations {
    requests: Collection<AllocationRequest>,
    replacements: Collection<Replacement>,
    allocator: Allocator,
}

impl Allocations {
    pub fn new(db: &mongodb::Database) -> Self {
        Self {
            requests: db.collection("allocations"),
            replacements: db.collection("replacements"),
            allocator: Allocator::new(db),
        }
    }

    /// A new order: record it and allocate it now if possible, else backorder it. Publishes
    /// exactly one of `OrderAllocated` / `OrderBackordered`. Returns `None` if inventory has
    /// already seen this order.
    pub async fn place(
        &self,
        uow: &mut UnitOfWork,
        incoming: &EventEnvelope<OrderPlaced>,
    ) -> Result<Option<RequestStatus>, AllocationError> {
        let order = &incoming.payload;
        if self
            .requests
            .find_one(doc! { "_id": &order.order_id })
            .session(uow.session())
            .await?
            .is_some()
        {
            return Ok(None);
        }

        let lines = merge_lines(&order.lines);
        let outcome = self
            .allocator
            .try_allocate(uow.session(), &lines, &[])
            .await?;
        let mut request = AllocationRequest {
            order_id: order.order_id.clone(),
            status: RequestStatus::Pending,
            lines,
            placed_at: DateTime::from_millis(order.placed_at.timestamp_millis()),
            correlation_id: incoming.correlation_id.clone(),
            allocated_at: None,
            allocation: None,
        };

        match outcome {
            Outcome::Allocated(allocated) => {
                let now = Utc::now();
                request.status = RequestStatus::Allocated;
                request.allocated_at = Some(DateTime::from_millis(now.timestamp_millis()));
                request.allocation = Some(allocated.clone());
                uow.publish(&EventEnvelope::caused_by(
                    OrderAllocated {
                        order_id: order.order_id.clone(),
                        lines: allocated,
                        allocated_at: now,
                    },
                    incoming,
                ))
                .await?;
            }
            Outcome::Short(shortages) => {
                uow.publish(&EventEnvelope::caused_by(
                    OrderBackordered {
                        order_id: order.order_id.clone(),
                        shortages,
                        backordered_at: Utc::now(),
                    },
                    incoming,
                ))
                .await?;
            }
        }
        let status = request.status;
        self.requests
            .insert_one(request)
            .session(uow.session())
            .await?;
        Ok(Some(status))
    }

    /// Stock of `sku` has just become available (stowed, or a count released or found it):
    /// retry what's waiting for it, within the caller's transaction. Replacements go first,
    /// since their orders are already part picked; then backorders, oldest first. Returns the
    /// ids of the orders that got stock.
    ///
    /// An older order that still can't be filled doesn't block a newer, smaller one.
    pub async fn retry_backorders<C>(
        &self,
        uow: &mut UnitOfWork,
        sku: u64,
        cause: &EventEnvelope<C>,
    ) -> Result<Vec<String>, AllocationError> {
        let mut filled = self.retry_replacements(uow, sku, cause).await?;
        filled.extend(self.retry_orders(uow, sku, cause).await?);
        Ok(filled)
    }

    async fn retry_orders<C>(
        &self,
        uow: &mut UnitOfWork,
        sku: u64,
        cause: &EventEnvelope<C>,
    ) -> Result<Vec<String>, AllocationError> {
        let waiting: Vec<AllocationRequest> = self
            .requests
            .find(doc! { "status": to_bson(&RequestStatus::Pending)?, "lines.sku": sku as i64 })
            .sort(doc! { "placed_at": 1 })
            .limit(RETRY_BATCH)
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;

        let mut allocated_orders = Vec::new();
        for request in waiting {
            let Outcome::Allocated(allocated) = self
                .allocator
                .try_allocate(uow.session(), &request.lines, &[])
                .await?
            else {
                continue;
            };
            let now = Utc::now();
            self.requests
                .update_one(
                    doc! { "_id": &request.order_id },
                    doc! { "$set": {
                        "status": to_bson(&RequestStatus::Allocated)?,
                        "allocated_at": DateTime::from_millis(now.timestamp_millis()),
                        "allocation": to_bson(&allocated)?,
                    } },
                )
                .session(uow.session())
                .await?;

            // Part of the order's story (its correlation id), caused by the restock.
            let mut event = EventEnvelope::new(OrderAllocated {
                order_id: request.order_id.clone(),
                lines: allocated,
                allocated_at: now,
            });
            event.correlation_id = request.correlation_id;
            event.causation_id = Some(cause.event_id.clone());
            uow.publish(&event).await?;
            allocated_orders.push(request.order_id);
        }
        Ok(allocated_orders)
    }

    /// Units were short at pick. Release their reservation in the short bin and reserve them
    /// again elsewhere, publishing `ReplacementAllocated`, or `ReplacementBackordered` if
    /// there's no stock to be had. Returns `None` if this short has already been handled.
    pub async fn replace(
        &self,
        uow: &mut UnitOfWork,
        incoming: &EventEnvelope<PickShorted>,
    ) -> Result<Option<RequestStatus>, AllocationError> {
        let short = &incoming.payload;
        if self
            .replacements
            .find_one(doc! { "_id": &short.short_id })
            .session(uow.session())
            .await?
            .is_some()
        {
            return Ok(None);
        }
        let missing = i64::from(short.missing());
        self.allocator
            .bin_stock
            .update_one(
                doc! { "_id": crate::model::BinStock::key(short.sku, &short.bin_id) },
                doc! { "$inc": { "reserved": -missing } },
            )
            .session(uow.session())
            .await?;
        self.allocator
            .sku_stock
            .update_one(
                doc! { "_id": short.sku as i64 },
                doc! { "$inc": { "reserved": -missing } },
            )
            .session(uow.session())
            .await?;

        let mut replacement = Replacement {
            replacement_id: short.short_id.clone(),
            order_id: short.order_id.clone(),
            sku: short.sku,
            quantity: short.missing(),
            status: RequestStatus::Pending,
            short_bin_id: short.bin_id.clone(),
            requested_at: DateTime::from_millis(short.reported_at.timestamp_millis()),
            correlation_id: incoming.correlation_id.clone(),
            allocated_at: None,
            bins: None,
        };
        // Whatever the books say, the short bin is the one place we know the units aren't.
        let exclude = [short.bin_id.clone()];
        self.allocate_replacement(uow, &mut replacement, &exclude, incoming, true)
            .await?;
        let status = replacement.status;
        self.replacements
            .insert_one(replacement)
            .session(uow.session())
            .await?;
        Ok(Some(status))
    }

    /// Try to reserve a replacement's units, updating `replacement` and publishing the outcome.
    /// A retry that still finds nothing publishes nothing (the order already knows it's waiting).
    async fn allocate_replacement<C>(
        &self,
        uow: &mut UnitOfWork,
        replacement: &mut Replacement,
        exclude: &[String],
        cause: &EventEnvelope<C>,
        first_attempt: bool,
    ) -> Result<(), AllocationError> {
        let line = OrderLine {
            sku: replacement.sku,
            quantity: replacement.quantity,
        };
        let outcome = self
            .allocator
            .try_allocate(uow.session(), &[line], exclude)
            .await?;
        let now = Utc::now();
        match outcome {
            Outcome::Allocated(mut lines) => {
                let bins = lines.pop().map(|l| l.bins).unwrap_or_default();
                replacement.status = RequestStatus::Allocated;
                replacement.allocated_at = Some(DateTime::from_millis(now.timestamp_millis()));
                replacement.bins = Some(bins.clone());
                let mut event = EventEnvelope::new(ReplacementAllocated {
                    replacement_id: replacement.replacement_id.clone(),
                    order_id: replacement.order_id.clone(),
                    sku: replacement.sku,
                    quantity: replacement.quantity,
                    bins,
                    allocated_at: now,
                });
                event.correlation_id = replacement.correlation_id.clone();
                event.causation_id = Some(cause.event_id.clone());
                uow.publish(&event).await?;
            }
            Outcome::Short(shortages) if first_attempt => {
                let mut event = EventEnvelope::new(ReplacementBackordered {
                    replacement_id: replacement.replacement_id.clone(),
                    order_id: replacement.order_id.clone(),
                    sku: replacement.sku,
                    quantity: replacement.quantity,
                    available: shortages.first().map_or(0, |s| s.available),
                    backordered_at: now,
                });
                event.correlation_id = replacement.correlation_id.clone();
                event.causation_id = Some(cause.event_id.clone());
                uow.publish(&event).await?;
            }
            Outcome::Short(_) => {}
        }
        Ok(())
    }

    async fn retry_replacements<C>(
        &self,
        uow: &mut UnitOfWork,
        sku: u64,
        cause: &EventEnvelope<C>,
    ) -> Result<Vec<String>, AllocationError> {
        let waiting: Vec<Replacement> = self
            .replacements
            .find(doc! { "status": to_bson(&RequestStatus::Pending)?, "sku": sku as i64 })
            .sort(doc! { "requested_at": 1 })
            .limit(RETRY_BATCH)
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        let mut filled = Vec::new();
        for mut replacement in waiting {
            self.allocate_replacement(uow, &mut replacement, &[], cause, false)
                .await?;
            if replacement.status != RequestStatus::Allocated {
                continue;
            }
            self.replacements
                .update_one(
                    doc! { "_id": &replacement.replacement_id },
                    doc! { "$set": {
                        "status": to_bson(&RequestStatus::Allocated)?,
                        "allocated_at": replacement.allocated_at,
                        "bins": to_bson(&replacement.bins)?,
                    } },
                )
                .session(uow.session())
                .await?;
            filled.push(replacement.order_id);
        }
        Ok(filled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_duplicate_skus_and_drops_zero_lines() {
        let merged = merge_lines(&[
            OrderLine {
                sku: 2,
                quantity: 1,
            },
            OrderLine {
                sku: 1,
                quantity: 2,
            },
            OrderLine {
                sku: 2,
                quantity: 3,
            },
            OrderLine {
                sku: 3,
                quantity: 0,
            },
        ]);
        assert_eq!(
            merged,
            vec![
                OrderLine {
                    sku: 1,
                    quantity: 2
                },
                OrderLine {
                    sku: 2,
                    quantity: 4
                },
            ]
        );
    }
}
