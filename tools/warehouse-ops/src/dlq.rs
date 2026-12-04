//! Dead-letter queue tooling.
//!
//! The tool tracks its own position in each dead-letter topic with a consumer group
//! (`warehouse-ops.dlq`). Messages after that position are **pending**; `replay` and `skip`
//! move the position forward, so nothing is ever replayed twice by accident and nothing is
//! deleted: `show --all` still shows the full history until Kafka's retention removes it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use common_events::topics;
use common_kafka::consumer::dlq_headers;
use common_kafka::{EventProducer, KafkaConfig, TopicAdmin};
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer};
use rdkafka::message::{Headers, Message};
use rdkafka::{ClientConfig, Offset, TopicPartitionList};

use crate::{DlqCommand, Result};

const GROUP: &str = "warehouse-ops.dlq";
const TIMEOUT: Duration = Duration::from_secs(10);
const PREVIEW_CHARS: usize = 300;

pub async fn run(config: &KafkaConfig, command: DlqCommand) -> Result<()> {
    let consumer: BaseConsumer = ClientConfig::new()
        .set("bootstrap.servers", &config.brokers)
        .set("group.id", GROUP)
        .set("enable.auto.commit", "false")
        .set("enable.auto.offset.store", "false")
        .create()?;

    match command {
        DlqCommand::List => list(config, &consumer),
        DlqCommand::Show { topic, all, full } => show(&consumer, &resolve(&topic), all, full),
        DlqCommand::Replay {
            topic,
            up_to,
            dry_run,
        } => replay(config, &consumer, &resolve(&topic), up_to, dry_run).await,
        DlqCommand::Skip { topic, up_to } => skip(&consumer, &resolve(&topic), up_to),
    }
}

/// Accept `inbound.items-received` as shorthand for `inbound.items-received.dlq`.
fn resolve(topic: &str) -> String {
    if topics::is_dead_letter(topic) {
        topic.to_string()
    } else {
        topics::dead_letter(topic)
    }
}

/// Where each partition of a dead-letter topic stands.
struct PartitionPosition {
    partition: i32,
    /// Oldest offset still retained.
    low: i64,
    /// Offset the next message will get.
    high: i64,
    /// First message not yet replayed or skipped.
    pending_from: i64,
}

impl PartitionPosition {
    fn total(&self) -> i64 {
        self.high - self.low
    }

    fn pending(&self) -> i64 {
        self.high - self.pending_from
    }
}

fn positions(consumer: &BaseConsumer, topic: &str) -> Result<Vec<PartitionPosition>> {
    let metadata = consumer.fetch_metadata(Some(topic), TIMEOUT)?;
    let partitions: Vec<i32> = metadata
        .topics()
        .iter()
        .find(|t| t.name() == topic)
        .filter(|t| t.error().is_none())
        .map(|t| t.partitions().iter().map(|p| p.id()).collect())
        .unwrap_or_default();
    if partitions.is_empty() {
        return Err(format!("topic {topic} does not exist").into());
    }

    let mut query = TopicPartitionList::new();
    for p in &partitions {
        query.add_partition(topic, *p);
    }
    let committed = consumer.committed_offsets(query, TIMEOUT)?;
    let committed: HashMap<i32, i64> = committed
        .elements_for_topic(topic)
        .iter()
        .filter_map(|e| match e.offset() {
            Offset::Offset(o) => Some((e.partition(), o)),
            _ => None,
        })
        .collect();

    let mut result = Vec::new();
    for partition in partitions {
        let (low, high) = consumer.fetch_watermarks(topic, partition, TIMEOUT)?;
        let pending_from = committed
            .get(&partition)
            .copied()
            .unwrap_or(low)
            .clamp(low, high);
        result.push(PartitionPosition {
            partition,
            low,
            high,
            pending_from,
        });
    }
    Ok(result)
}

struct DeadLetter {
    partition: i32,
    offset: i64,
    key: String,
    payload: Vec<u8>,
    headers: Vec<(String, String)>,
    pending: bool,
}

impl DeadLetter {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Read messages from each partition's pending position (or from the oldest retained message
/// when `all`) up to the current end.
fn read(consumer: &BaseConsumer, topic: &str, all: bool) -> Result<Vec<DeadLetter>> {
    let positions = positions(consumer, topic)?;
    let pending_from: HashMap<i32, i64> = positions
        .iter()
        .map(|p| (p.partition, p.pending_from))
        .collect();

    let mut assignment = TopicPartitionList::new();
    let mut end: HashMap<i32, i64> = HashMap::new();
    for p in &positions {
        let start = if all { p.low } else { p.pending_from };
        if start < p.high {
            assignment.add_partition_offset(topic, p.partition, Offset::Offset(start))?;
            end.insert(p.partition, p.high);
        }
    }
    if end.is_empty() {
        return Ok(Vec::new());
    }

    consumer.assign(&assignment)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut messages = Vec::new();

    while !end.is_empty() {
        if Instant::now() > deadline {
            return Err("timed out reading the dead-letter topic".into());
        }
        let Some(result) = consumer.poll(Duration::from_millis(500)) else {
            continue;
        };
        let m = result?;
        let partition = m.partition();
        let headers = m
            .headers()
            .map(|h| {
                h.iter()
                    .map(|h| {
                        let value = String::from_utf8_lossy(h.value.unwrap_or_default());
                        (h.key.to_string(), value.into_owned())
                    })
                    .collect()
            })
            .unwrap_or_default();

        messages.push(DeadLetter {
            partition,
            offset: m.offset(),
            key: String::from_utf8_lossy(m.key().unwrap_or_default()).into_owned(),
            payload: m.payload().unwrap_or_default().to_vec(),
            headers,
            pending: m.offset() >= pending_from[&partition],
        });

        if end
            .get(&partition)
            .is_some_and(|&high| m.offset() + 1 >= high)
        {
            end.remove(&partition);
        }
    }
    consumer.unassign()?;

    messages.sort_by_key(|m| (m.partition, m.offset));
    Ok(messages)
}

fn list(config: &KafkaConfig, consumer: &BaseConsumer) -> Result<()> {
    let mut names: Vec<String> = TopicAdmin::new(config)?
        .existing_topics()?
        .into_keys()
        .filter(|t| topics::is_dead_letter(t))
        .collect();
    names.sort();

    if names.is_empty() {
        println!("No dead-letter topics on the broker.");
        return Ok(());
    }

    println!(
        "{:<45} {:>7} {:>8}",
        "DEAD-LETTER TOPIC", "TOTAL", "PENDING"
    );
    for name in names {
        let positions = positions(consumer, &name)?;
        let total: i64 = positions.iter().map(PartitionPosition::total).sum();
        let pending: i64 = positions.iter().map(PartitionPosition::pending).sum();
        println!("{name:<45} {total:>7} {pending:>8}");
    }
    Ok(())
}

fn show(consumer: &BaseConsumer, topic: &str, all: bool, full: bool) -> Result<()> {
    let messages = read(consumer, topic, all)?;
    if messages.is_empty() {
        println!(
            "No {}messages in {topic}.",
            if all { "" } else { "pending " }
        );
        return Ok(());
    }

    for m in &messages {
        let state = if m.pending { "PENDING" } else { "handled" };
        println!("── {topic}[{}] offset {}  {state}", m.partition, m.offset);
        println!(
            "   from      {}[{}] offset {}  (group {})",
            m.header(dlq_headers::ORIGINAL_TOPIC).unwrap_or("?"),
            m.header(dlq_headers::ORIGINAL_PARTITION).unwrap_or("?"),
            m.header(dlq_headers::ORIGINAL_OFFSET).unwrap_or("?"),
            m.header(dlq_headers::CONSUMER_GROUP).unwrap_or("?"),
        );
        if let Some(at) = m.header(dlq_headers::FAILED_AT) {
            println!("   failed at {at}");
        }
        println!(
            "   error     {}",
            m.header(dlq_headers::ERROR).unwrap_or("?")
        );
        if let Some(event_type) = m.header("event_type") {
            println!(
                "   event     {event_type} {}",
                m.header("event_id").unwrap_or("")
            );
        }
        if let Some(from) = m.header(dlq_headers::REPLAYED_FROM) {
            println!("   replay of {from}");
        }
        println!("   key       {}", m.key);

        let payload = String::from_utf8_lossy(&m.payload);
        if full || payload.chars().count() <= PREVIEW_CHARS {
            println!("   payload   {payload}");
        } else {
            let preview: String = payload.chars().take(PREVIEW_CHARS).collect();
            println!("   payload   {preview}… (--full to see all)");
        }
        println!();
    }

    let pending = messages.iter().filter(|m| m.pending).count();
    println!("{} message(s), {pending} pending.", messages.len());
    Ok(())
}

async fn replay(
    config: &KafkaConfig,
    consumer: &BaseConsumer,
    topic: &str,
    up_to: Option<i64>,
    dry_run: bool,
) -> Result<()> {
    let messages: Vec<DeadLetter> = read(consumer, topic, false)?
        .into_iter()
        .filter(|m| up_to.is_none_or(|limit| m.offset <= limit))
        .collect();
    if messages.is_empty() {
        println!("Nothing pending in {topic}.");
        return Ok(());
    }

    // Refuse up-front rather than replaying half a batch.
    if let Some(m) = messages
        .iter()
        .find(|m| m.header(dlq_headers::ORIGINAL_TOPIC).is_none())
    {
        return Err(format!(
            "offset {} has no {} header, so its destination is unknown; skip it instead",
            m.offset,
            dlq_headers::ORIGINAL_TOPIC
        )
        .into());
    }

    let producer = (!dry_run).then(|| EventProducer::new(config)).transpose()?;
    let mut next_position: HashMap<i32, i64> = HashMap::new();

    for m in &messages {
        let target = m.header(dlq_headers::ORIGINAL_TOPIC).unwrap_or_default();
        let replayed_from = format!("{topic}[{}]@{}", m.partition, m.offset);
        println!(
            "{} offset {} -> {target} (key {})",
            if dry_run { "would replay" } else { "replaying" },
            m.offset,
            m.key
        );

        if let Some(producer) = &producer {
            // Restore the message as it originally was, plus a note of where it came from.
            let mut headers: Vec<(&str, &str)> = m
                .headers
                .iter()
                .filter(|(k, _)| !k.starts_with(dlq_headers::PREFIX))
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            headers.push((dlq_headers::REPLAYED_FROM, &replayed_from));

            producer.send(target, &m.key, &m.payload, &headers).await?;
            next_position.insert(m.partition, m.offset + 1);
        }
    }

    if dry_run {
        println!(
            "\nDry run: {} message(s) would be replayed.",
            messages.len()
        );
        return Ok(());
    }

    commit(consumer, topic, &next_position)?;
    println!(
        "\nReplayed {} message(s). Any that fail again will reappear as new pending messages.",
        messages.len()
    );
    Ok(())
}

fn skip(consumer: &BaseConsumer, topic: &str, up_to: Option<i64>) -> Result<()> {
    let mut next_position = HashMap::new();
    let mut skipped = 0;
    for p in positions(consumer, topic)? {
        let end = up_to.map_or(p.high, |limit| (limit + 1).min(p.high));
        if end > p.pending_from {
            skipped += end - p.pending_from;
            next_position.insert(p.partition, end);
        }
    }
    if skipped == 0 {
        println!("Nothing pending in {topic}.");
        return Ok(());
    }
    commit(consumer, topic, &next_position)?;
    println!("Marked {skipped} message(s) as handled without replaying.");
    Ok(())
}

fn commit(consumer: &BaseConsumer, topic: &str, positions: &HashMap<i32, i64>) -> Result<()> {
    let mut list = TopicPartitionList::new();
    for (partition, offset) in positions {
        list.add_partition_offset(topic, *partition, Offset::Offset(*offset))?;
    }
    consumer.commit(&list, CommitMode::Sync)?;
    Ok(())
}
