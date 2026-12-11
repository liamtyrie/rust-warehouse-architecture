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

use common_events::Sku;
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
    pub sku: Sku,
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
    let mut merged: BTreeMap<Sku, u32> = BTreeMap::new();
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
                    doc! { "_id": line.sku },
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
        sku: Sku,
        exclude: &[String],
    ) -> Result<Vec<Candidate>, AllocationError> {
        let mut cursor = self
            .bin_stock
            .aggregate([
                doc! { "$match": {
                    "sku": sku,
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

/// Backorders for a SKU are read this many at a time when it's restocked, oldest first, until
/// the SKU's stock is all promised or everything waiting has been tried.
const RETRY_PAGE: i64 = 25;

/// At most this many waiting requests are tried per restock, to keep one transaction bounded.
/// Anything past it is tried on the next restock of the SKU.
const RETRY_LIMIT: usize = 500;

/// The pending requests after `after` (a sort key and `_id`), oldest first.
fn page_filter(base: Document, field: &str, after: Option<&(DateTime, String)>) -> Document {
    let Some((at, id)) = after else {
        return base;
    };
    let mut filter = base;
    filter.insert(
        "$or",
        vec![
            doc! { field: { "$gt": at } },
            doc! { field: at, "_id": { "$gt": id } },
        ],
    );
    filter
}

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
        sku: Sku,
        cause: &EventEnvelope<C>,
    ) -> Result<Vec<String>, AllocationError> {
        let mut filled = self.retry_replacements(uow, sku, cause).await?;
        filled.extend(self.retry_orders(uow, sku, cause).await?);
        Ok(filled)
    }

    async fn retry_orders<C>(
        &self,
        uow: &mut UnitOfWork,
        sku: Sku,
        cause: &EventEnvelope<C>,
    ) -> Result<Vec<String>, AllocationError> {
        let base = doc! { "status": to_bson(&RequestStatus::Pending)?, "lines.sku": sku };
        let mut after: Option<(DateTime, String)> = None;
        let mut tried = 0;
        let mut allocated_orders = Vec::new();
        'pages: while tried < RETRY_LIMIT {
            let page: Vec<AllocationRequest> = self
                .requests
                .find(page_filter(base.clone(), "placed_at", after.as_ref()))
                .sort(doc! { "placed_at": 1, "_id": 1 })
                .limit(RETRY_PAGE)
                .session(uow.session())
                .await?
                .stream(uow.session())
                .try_collect()
                .await?;
            let Some(last) = page.last() else { break };
            after = Some((last.placed_at, last.order_id.clone()));
            let full_page = page.len() as i64 == RETRY_PAGE;

            for request in page {
                tried += 1;
                let allocated = match self
                    .allocator
                    .try_allocate(uow.session(), &request.lines, &[])
                    .await?
                {
                    Outcome::Allocated(allocated) => allocated,
                    // None of this SKU left to promise: nothing further down can be filled.
                    Outcome::Short(shortages)
                        if shortages.iter().any(|s| s.sku == sku && s.available <= 0) =>
                    {
                        break 'pages;
                    }
                    Outcome::Short(_) => continue,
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
            if !full_page {
                break;
            }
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
                doc! { "_id": short.sku },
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
    /// Returns the units available when it's short, `None` when it was allocated.
    async fn allocate_replacement<C>(
        &self,
        uow: &mut UnitOfWork,
        replacement: &mut Replacement,
        exclude: &[String],
        cause: &EventEnvelope<C>,
        first_attempt: bool,
    ) -> Result<Option<i64>, AllocationError> {
        let line = OrderLine {
            sku: replacement.sku,
            quantity: replacement.quantity,
        };
        let outcome = self
            .allocator
            .try_allocate(uow.session(), &[line], exclude)
            .await?;
        let now = Utc::now();
        let available = match &outcome {
            Outcome::Allocated(_) => None,
            Outcome::Short(shortages) => Some(shortages.first().map_or(0, |s| s.available)),
        };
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
        Ok(available)
    }

    async fn retry_replacements<C>(
        &self,
        uow: &mut UnitOfWork,
        sku: Sku,
        cause: &EventEnvelope<C>,
    ) -> Result<Vec<String>, AllocationError> {
        let base = doc! { "status": to_bson(&RequestStatus::Pending)?, "sku": sku };
        let mut after: Option<(DateTime, String)> = None;
        let mut tried = 0;
        let mut filled = Vec::new();
        'pages: while tried < RETRY_LIMIT {
            let page: Vec<Replacement> = self
                .replacements
                .find(page_filter(base.clone(), "requested_at", after.as_ref()))
                .sort(doc! { "requested_at": 1, "_id": 1 })
                .limit(RETRY_PAGE)
                .session(uow.session())
                .await?
                .stream(uow.session())
                .try_collect()
                .await?;
            let Some(last) = page.last() else { break };
            after = Some((last.requested_at, last.replacement_id.clone()));
            let full_page = page.len() as i64 == RETRY_PAGE;

            for mut replacement in page {
                tried += 1;
                match self
                    .allocate_replacement(uow, &mut replacement, &[], cause, false)
                    .await?
                {
                    None => {}
                    // None of this SKU left: nothing further down can be filled.
                    Some(available) if available <= 0 => break 'pages,
                    Some(_) => continue,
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
            if !full_page {
                break;
            }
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
                sku: Sku::example(2),
                quantity: 1,
            },
            OrderLine {
                sku: Sku::example(1),
                quantity: 2,
            },
            OrderLine {
                sku: Sku::example(2),
                quantity: 3,
            },
            OrderLine {
                sku: Sku::example(3),
                quantity: 0,
            },
        ]);
        assert_eq!(
            merged,
            vec![
                OrderLine {
                    sku: Sku::example(1),
                    quantity: 2
                },
                OrderLine {
                    sku: Sku::example(2),
                    quantity: 4
                },
            ]
        );
    }

    /// Needs MongoDB running as a replica set (`docker compose up`), for transactions. Uses a
    /// database of its own and drops it. Run with `cargo test -p inventory-service -- --ignored`.
    #[tokio::test]
    #[ignore = "needs MongoDB"]
    async fn a_restock_reaches_backorders_past_the_first_page() {
        let name = format!(
            "warehouse_test_{}",
            Utc::now().timestamp_nanos_opt().unwrap()
        );
        let db = common_outbox::connect(&name).await.unwrap();
        let sku = Sku::example(42);
        let start = Utc::now().timestamp_millis() - 3_600_000;
        let request = |n: i64, quantity: u32| AllocationRequest {
            order_id: format!("order-{n:02}"),
            status: RequestStatus::Pending,
            lines: vec![OrderLine { sku, quantity }],
            placed_at: DateTime::from_millis(start + n * 1_000),
            correlation_id: format!("order-{n:02}"),
            allocated_at: None,
            allocation: None,
        };
        // More orders than one page wants 2 units each; the newest wants 1.
        let mut waiting: Vec<_> = (0..RETRY_PAGE + 5).map(|n| request(n, 2)).collect();
        waiting.push(request(RETRY_PAGE + 5, 1));
        db.collection::<AllocationRequest>("allocations")
            .insert_many(&waiting)
            .await
            .unwrap();
        // One unit arrives.
        db.collection::<Document>("bin_stock")
            .insert_one(
                doc! { "_id": crate::model::BinStock::key(sku, "B1"), "sku": Sku::example(42), "bin_id": "B1", "on_hand": 1_i64 },
            )
            .await
            .unwrap();
        db.collection::<Document>("sku_stock")
            .insert_one(doc! { "_id": Sku::example(42), "on_hand": 1_i64, "reserved": 0_i64 })
            .await
            .unwrap();

        let outbox = common_outbox::Outbox::new(db.clone());
        let allocations = Allocations::new(&db);
        let cause = EventEnvelope::new(OrderAllocated {
            order_id: "restock".into(),
            lines: vec![],
            allocated_at: Utc::now(),
        });
        let mut uow = outbox.begin().await.unwrap();
        let filled = allocations
            .retry_backorders(&mut uow, sku, &cause)
            .await
            .unwrap();
        uow.commit().await.unwrap();
        let reserved = db
            .collection::<Document>("sku_stock")
            .find_one(doc! { "_id": Sku::example(42) })
            .await
            .unwrap()
            .unwrap()
            .get_i64("reserved")
            .unwrap();
        db.drop().await.unwrap();

        let newest = format!("order-{:02}", RETRY_PAGE + 5);
        assert_eq!(filled, vec![newest]);
        assert_eq!(reserved, 1);
    }
}
