//! Read-only views of topics and consumer groups: where each partition starts and ends, and how
//! far a group has got. Used by `warehouse-ops` and the dashboard API.
//!
//! These calls block (librdkafka metadata requests); call them from `spawn_blocking` in async
//! code.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rdkafka::consumer::{BaseConsumer, Consumer, ConsumerContext};
use rdkafka::{ClientConfig, Offset, TopicPartitionList};

use crate::error::{KafkaError, KafkaResult};
use crate::KafkaConfig;

/// One partition of a topic, as seen by one consumer group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartitionPosition {
    pub partition: i32,
    /// Oldest offset still retained.
    pub low: i64,
    /// Offset the next message will get.
    pub high: i64,
    /// The group's committed offset, if it has ever committed one.
    pub committed: Option<i64>,
}

impl PartitionPosition {
    /// Messages currently retained.
    pub fn retained(&self) -> i64 {
        self.high - self.low
    }

    /// First offset the group hasn't processed. A group with no commit starts at the oldest
    /// retained message (all our consumers use `auto.offset.reset = earliest`).
    pub fn next(&self) -> i64 {
        self.committed
            .unwrap_or(self.low)
            .clamp(self.low, self.high)
    }

    /// Messages the group still has to process.
    pub fn lag(&self) -> i64 {
        self.high - self.next()
    }
}

/// Positions of every partition of `topic` for the group `consumer` belongs to. The consumer
/// doesn't need to be subscribed; it is only used to ask the broker.
pub fn positions<C: ConsumerContext>(
    consumer: &BaseConsumer<C>,
    topic: &str,
    timeout: Duration,
) -> KafkaResult<Vec<PartitionPosition>> {
    let metadata = consumer
        .fetch_metadata(Some(topic), timeout)
        .map_err(|e| KafkaError::Timeout(e.to_string()))?;
    let partitions: Vec<i32> = metadata
        .topics()
        .iter()
        .find(|t| t.name() == topic)
        .filter(|t| t.error().is_none())
        .map(|t| t.partitions().iter().map(|p| p.id()).collect())
        .unwrap_or_default();
    if partitions.is_empty() {
        return Err(KafkaError::TopicNotFound(topic.to_string()));
    }

    let mut query = TopicPartitionList::new();
    for p in &partitions {
        query.add_partition(topic, *p);
    }
    let committed: HashMap<i32, i64> = consumer
        .committed_offsets(query, timeout)
        .map_err(|e| KafkaError::Timeout(e.to_string()))?
        .elements_for_topic(topic)
        .iter()
        .filter_map(|e| match e.offset() {
            Offset::Offset(o) => Some((e.partition(), o)),
            _ => None,
        })
        .collect();

    partitions
        .into_iter()
        .map(|partition| {
            let (low, high) = consumer
                .fetch_watermarks(topic, partition, timeout)
                .map_err(|e| KafkaError::Timeout(e.to_string()))?;
            Ok(PartitionPosition {
                partition,
                low,
                high,
                committed: committed.get(&partition).copied(),
            })
        })
        .collect()
}

/// Looks up positions for any consumer group, keeping one (never-subscribed) client per group
/// so repeated polling doesn't open a new connection each time.
pub struct GroupInspector {
    config: KafkaConfig,
    timeout: Duration,
    clients: Mutex<HashMap<String, Arc<BaseConsumer>>>,
}

impl GroupInspector {
    pub fn new(config: &KafkaConfig, timeout: Duration) -> Self {
        Self {
            config: config.clone(),
            timeout,
            clients: Mutex::new(HashMap::new()),
        }
    }

    pub fn positions(&self, group: &str, topic: &str) -> KafkaResult<Vec<PartitionPosition>> {
        positions(&*self.client(group)?, topic, self.timeout)
    }

    fn client(&self, group: &str) -> KafkaResult<Arc<BaseConsumer>> {
        let mut clients = self.clients.lock().unwrap();
        if let Some(client) = clients.get(group) {
            return Ok(client.clone());
        }
        let client: BaseConsumer = ClientConfig::new()
            .set("bootstrap.servers", &self.config.brokers)
            .set("group.id", group)
            .set("enable.auto.commit", "false")
            .create()
            .map_err(|e| KafkaError::ClientCreation(e.to_string()))?;
        let client = Arc::new(client);
        clients.insert(group.to_string(), client.clone());
        Ok(client)
    }
}
