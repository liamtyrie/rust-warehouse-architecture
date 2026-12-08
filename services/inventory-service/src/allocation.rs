//! Allocation: reserving stock for orders.
//!
//! Inventory is the system of record for what's where, so it decides whether an order can be
//! fulfilled and from which bins. Reservations are all-or-nothing per order: either every line is
//! reserved (`OrderAllocated`, with bins) or nothing is (`OrderBackordered`). A backordered
//! order is kept as a pending request and retried, oldest first, when stock for one of its SKUs
//! is stowed.
//!
//! Everything runs inside the caller's transaction. Two allocations racing for the same stock
//! touch the same `sku_stock` document, so one gets a write conflict and is retried: stock is
//! never promised twice.

use std::collections::BTreeMap;

use chrono::Utc;
use common_events::inventory::{
    AllocatedLine, BinAllocation, OrderAllocated, OrderBackordered, Shortage,
};
use common_events::orders::{OrderLine, OrderPlaced};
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
    /// Bin balances don't add up to the SKU balance. Shouldn't happen; aborts the transaction.
    #[error("bin stock for sku {0} doesn't cover its SKU balance")]
    Inconsistent(u64),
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

impl Allocator {
    pub fn new(db: &mongodb::Database) -> Self {
        Self {
            sku_stock: db.collection("sku_stock"),
            bin_stock: db.collection("bin_stock"),
        }
    }

    /// Reserve every line, or nothing. Checks all lines before changing anything, so a
    /// shortfall leaves the transaction untouched.
    pub async fn try_allocate(
        &self,
        session: &mut ClientSession,
        lines: &[OrderLine],
    ) -> Result<Outcome, AllocationError> {
        let mut shortages = Vec::new();
        for line in lines {
            let available = self
                .sku_stock
                .find_one(doc! { "_id": line.sku as i64 })
                .session(&mut *session)
                .await?
                .map_or(0, |s| s.on_hand - s.reserved);
            if available < i64::from(line.quantity) {
                shortages.push(Shortage {
                    sku: line.sku,
                    requested: line.quantity,
                    available: available.max(0),
                });
            }
        }
        if !shortages.is_empty() {
            return Ok(Outcome::Short(shortages));
        }

        let mut allocated = Vec::with_capacity(lines.len());
        for line in lines {
            let bins = self.reserve_bins(session, line).await?;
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

    /// Reserve a line's units in bins, fullest-available first, so an order is picked from as
    /// few locations as possible.
    async fn reserve_bins(
        &self,
        session: &mut ClientSession,
        line: &OrderLine,
    ) -> Result<Vec<BinAllocation>, AllocationError> {
        let mut cursor = self
            .bin_stock
            .aggregate([
                doc! { "$match": { "sku": line.sku as i64 } },
                doc! { "$addFields": {
                    "available": { "$subtract": ["$on_hand", { "$ifNull": ["$reserved", 0] }] }
                } },
                doc! { "$match": { "available": { "$gt": 0 } } },
                doc! { "$sort": { "available": -1, "_id": 1 } },
            ])
            .session(&mut *session)
            .await?;

        #[derive(Deserialize)]
        struct Candidate {
            #[serde(rename = "_id")]
            id: String,
            bin_id: String,
            available: i64,
        }

        let mut remaining = i64::from(line.quantity);
        let mut picks = Vec::new();
        while remaining > 0 {
            let Some(document) = cursor.next(&mut *session).await.transpose()? else {
                break;
            };
            let candidate: Candidate =
                from_document(document).map_err(mongodb::error::Error::from)?;
            let take = remaining.min(candidate.available);
            picks.push((candidate.id, candidate.bin_id, take));
            remaining -= take;
        }
        drop(cursor);
        if remaining > 0 {
            return Err(AllocationError::Inconsistent(line.sku));
        }

        let mut bins = Vec::with_capacity(picks.len());
        for (id, bin_id, take) in picks {
            self.bin_stock
                .update_one(doc! { "_id": id }, doc! { "$inc": { "reserved": take } })
                .session(&mut *session)
                .await?;
            bins.push(BinAllocation {
                bin_id,
                quantity: take as u32,
            });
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
    allocator: Allocator,
}

impl Allocations {
    pub fn new(db: &mongodb::Database) -> Self {
        Self {
            requests: db.collection("allocations"),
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
        let outcome = self.allocator.try_allocate(uow.session(), &lines).await?;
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

    /// Stock of `sku` has just gone up: retry backorders that include it, oldest first, within
    /// the caller's transaction. Returns the ids of the orders that are now allocated.
    ///
    /// An older order that still can't be filled doesn't block a newer, smaller one.
    pub async fn retry_backorders<C>(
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
                .try_allocate(uow.session(), &request.lines)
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
