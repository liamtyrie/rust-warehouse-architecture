//! Every Kafka topic in the system and how it should be configured.
//!
//! Topics are declared here, in one place, rather than auto-created by the broker on first use
//! (auto-creation is disabled in docker-compose). Each service creates the topics it uses on
//! start-up from these specs, and `warehouse-ops topics` shows how the broker compares.
//!
//! ## Partition counts
//!
//! Partitions cap how many instances of a consumer group can share the work: with 6 partitions,
//! up to 6 stow instances each own a slice. Partitions can be added later but **never removed**,
//! and adding them changes which partition a key maps to, which breaks per-key ordering for
//! anything in flight. So pick a count with headroom up-front:
//!
//! - **6** for the main flow topics: room for 1, 2, 3 or 6 instances to divide the work evenly,
//!   and still cheap for a broker at this scale.
//! - **3** for the catalog, Problem Solve, pick exceptions and counts: low volume.
//! - **1** for dead-letter topics: trickle volume, and one partition keeps failures in the order
//!   they happened, which is easier to reason about when replaying.
//!
//! ## Retention
//!
//! - Flow topics keep 7 days: long enough to replay a consumer after an incident.
//! - The catalog topic is **compacted**: Kafka keeps the latest event per key (SKU) forever, so a
//!   brand-new service can rebuild a full product copy by reading the topic from the start.
//! - Dead-letter topics keep 30 days, so nothing is lost before someone gets to it.

use std::time::Duration;

pub const PRODUCT_DETAILS_CHANGED: &str = "catalog.product-details-changed";
pub const ITEMS_RECEIVED: &str = "inbound.items-received";
pub const ITEM_STOWED: &str = "stow.item-stowed";
pub const STOCK_LEVEL_CHANGED: &str = "inventory.stock-level-changed";
pub const ORDER_PLACED: &str = "orders.order-placed";
/// Allocation outcomes (`OrderAllocated`, `OrderBackordered`), keyed by order.
pub const ORDER_ALLOCATIONS: &str = "inventory.order-allocations";
/// Problem Solve's intake. Unlike the other topics it has more than one producer: receive
/// (damaged on arrival) and stow (nowhere to put it).
pub const PROBLEM_REPORTED: &str = "problem-solve.reported";
pub const PROBLEM_RESOLVED: &str = "problem-solve.resolved";
/// One event per bin visited: units taken out of a bin into an order's tote.
pub const ITEM_PICKED: &str = "picking.item-picked";
/// Order-level picking progress: `OrderPickingStarted`, then `OrderPicked`.
pub const ORDER_PICKING: &str = "picking.order-progress";
/// Picks that didn't go to plan (`PickShorted`), keyed by bin.
pub const PICK_EXCEPTIONS: &str = "picking.pick-exceptions";
/// ICQA counts: `CountRequested` (the bin goes on hold), then `BinCounted`. Keyed by bin, so
/// a bin's counts are applied in order.
pub const BIN_COUNTS: &str = "icqa.bin-counts";
/// Corrections to stock records made from counts (`StockAdjusted`), keyed by bin.
pub const STOCK_ADJUSTMENTS: &str = "inventory.stock-adjustments";
/// Orders packed and labelled (`OrderPacked`), keyed by order.
pub const ORDER_PACKED: &str = "packing.order-packed";
/// Orders whose last package has left on a trailer (`OrderShipped`), keyed by order.
pub const ORDER_SHIPPED: &str = "shipping.order-shipped";
/// Trailers that have left, with their manifests (`TrailerDeparted`), keyed by trailer.
pub const TRAILER_DEPARTED: &str = "shipping.trailer-departed";

const DEAD_LETTER_SUFFIX: &str = ".dlq";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Messages a consumer could not process are parked on `<topic>.dlq`.
pub fn dead_letter(topic: &str) -> String {
    format!("{topic}{DEAD_LETTER_SUFFIX}")
}

pub fn is_dead_letter(topic: &str) -> bool {
    topic.ends_with(DEAD_LETTER_SUFFIX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    /// Delete messages older than the retention period.
    Delete { retention: Duration },
    /// Keep only the latest message per key, indefinitely.
    Compact,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicSpec {
    pub name: String,
    pub partitions: i32,
    pub cleanup: Cleanup,
}

impl TopicSpec {
    fn new(name: &str, partitions: i32, cleanup: Cleanup) -> Self {
        Self {
            name: name.to_string(),
            partitions,
            cleanup,
        }
    }

    /// The dead-letter topic for this topic.
    pub fn dead_letter(&self) -> TopicSpec {
        TopicSpec::new(
            &dead_letter(&self.name),
            1,
            Cleanup::Delete {
                retention: 30 * DAY,
            },
        )
    }
}

/// The main (non-dead-letter) topics.
pub fn main_topics() -> Vec<TopicSpec> {
    let flow = Cleanup::Delete { retention: 7 * DAY };
    vec![
        TopicSpec::new(PRODUCT_DETAILS_CHANGED, 3, Cleanup::Compact),
        TopicSpec::new(ITEMS_RECEIVED, 6, flow),
        TopicSpec::new(ITEM_STOWED, 6, flow),
        TopicSpec::new(STOCK_LEVEL_CHANGED, 6, flow),
        TopicSpec::new(ORDER_PLACED, 6, flow),
        TopicSpec::new(ORDER_ALLOCATIONS, 6, flow),
        TopicSpec::new(PROBLEM_REPORTED, 3, flow),
        TopicSpec::new(PROBLEM_RESOLVED, 3, flow),
        TopicSpec::new(ITEM_PICKED, 6, flow),
        TopicSpec::new(ORDER_PICKING, 6, flow),
        TopicSpec::new(PICK_EXCEPTIONS, 3, flow),
        TopicSpec::new(BIN_COUNTS, 3, flow),
        TopicSpec::new(STOCK_ADJUSTMENTS, 3, flow),
        TopicSpec::new(ORDER_PACKED, 6, flow),
        TopicSpec::new(ORDER_SHIPPED, 6, flow),
        TopicSpec::new(TRAILER_DEPARTED, 3, flow),
    ]
}

/// Every topic, including a dead-letter topic for each main topic.
pub fn all() -> Vec<TopicSpec> {
    main_topics()
        .into_iter()
        .flat_map(|t| {
            let dlq = t.dead_letter();
            [t, dlq]
        })
        .collect()
}

/// The spec for a topic by name (main or dead-letter).
pub fn spec(name: &str) -> Option<TopicSpec> {
    all().into_iter().find(|t| t.name == name)
}

/// Specs for a service: the topics it produces to and consumes, each with its dead-letter
/// topic. Consumers write to those when giving up on a message; producers create them too, so
/// a topic nothing consumes yet still has the dead-letter topic `all()` declares for it.
pub fn for_service(produces: &[&str], consumes: &[&str]) -> Vec<TopicSpec> {
    let mut specs: Vec<TopicSpec> = Vec::new();
    let known = |name: &str| spec(name).unwrap_or_else(|| panic!("unknown topic {name}"));
    for name in produces.iter().chain(consumes) {
        let topic = known(name);
        specs.push(topic.dead_letter());
        specs.push(topic);
    }
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    specs.dedup();
    specs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_main_topic_has_a_dead_letter_topic() {
        let all = all();
        for t in main_topics() {
            assert!(all.iter().any(|d| d.name == dead_letter(&t.name)));
        }
        assert_eq!(all.len(), main_topics().len() * 2);
    }

    #[test]
    fn for_service_includes_every_topics_dead_letter_topic() {
        let names: Vec<String> = for_service(&[ITEM_STOWED], &[ITEMS_RECEIVED])
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(
            names,
            [
                ITEMS_RECEIVED.to_string(),
                dead_letter(ITEMS_RECEIVED),
                ITEM_STOWED.to_string(),
                dead_letter(ITEM_STOWED),
            ]
        );
    }

    #[test]
    fn catalog_is_compacted() {
        assert_eq!(
            spec(PRODUCT_DETAILS_CHANGED).unwrap().cleanup,
            Cleanup::Compact
        );
    }
}
