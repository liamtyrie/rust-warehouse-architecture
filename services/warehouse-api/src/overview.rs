//! `GET /api/overview`: the state of the whole system in one response.

use std::time::Duration;

use axum::extract::State;
use axum::Json;
use common_events::topics;
use common_kafka::{GroupInspector, PartitionPosition};
use serde::Serialize;
use serde_json::Value;

use crate::AppState;

/// The event flow, in order: each topic, the service that publishes it, and the consumer groups
/// that read it. (Mirrors the services' `CONSUMER_GROUP` constants.)
const FLOW: &[(&str, &str, &[&str])] = &[
    (
        topics::PRODUCT_DETAILS_CHANGED,
        "catalog-service",
        &[
            "stow-service.catalog",
            "order-service.catalog",
            "pack-service.catalog",
        ],
    ),
    (topics::ITEMS_RECEIVED, "inbound-relay", &["stow-service"]),
    (topics::ITEM_STOWED, "stow-service", &["inventory-service"]),
    (
        topics::STOCK_LEVEL_CHANGED,
        "inventory-service",
        &["stow-service.stock-levels"],
    ),
    (
        topics::PROBLEM_REPORTED,
        "inbound-relay, stow-service",
        &["problem-solve-service"],
    ),
    (
        topics::PROBLEM_RESOLVED,
        "problem-solve-service",
        &["stow-service.restow"],
    ),
    (
        topics::ORDER_PLACED,
        "order-service",
        &["inventory-service.orders", "ship-service.orders"],
    ),
    (
        topics::ORDER_ALLOCATIONS,
        "inventory-service",
        &["order-service", "pick-service"],
    ),
    (
        topics::ITEM_PICKED,
        "pick-service",
        &["inventory-service.picks"],
    ),
    (
        topics::ORDER_PICKING,
        "pick-service",
        &["order-service.picking", "pack-service"],
    ),
    (
        topics::PICK_EXCEPTIONS,
        "pick-service",
        &["inventory-service.pick-exceptions", "icqa-service"],
    ),
    (
        topics::BIN_COUNTS,
        "icqa-service",
        &["inventory-service.counts"],
    ),
    (
        topics::STOCK_ADJUSTMENTS,
        "inventory-service",
        &["icqa-service.adjustments"],
    ),
    (
        topics::ORDER_PACKED,
        "pack-service",
        &["ship-service", "order-service.packing"],
    ),
    (
        topics::ORDER_SHIPPED,
        "ship-service",
        &["order-service.shipping"],
    ),
    (
        topics::TRAILER_DEPARTED,
        "ship-service",
        &["delivery-service"],
    ),
];

/// Group whose position in a dead-letter topic marks what's been handled (`warehouse-ops`).
const DLQ_GROUP: &str = "warehouse-ops.dlq";
/// Used only to read watermarks of topics nobody consumes yet; never commits.
const OBSERVER_GROUP: &str = "warehouse-api";
const KAFKA_DEADLINE: Duration = Duration::from_secs(8);

#[derive(Serialize)]
pub struct Overview {
    generated_at: String,
    services: Vec<ServiceStatus>,
    topics: Vec<TopicStatus>,
}

#[derive(Serialize)]
struct ServiceStatus {
    name: String,
    status: String,
    checks: Value,
    outbox: Option<Value>,
}

#[derive(Serialize)]
struct TopicStatus {
    name: String,
    partitions: usize,
    messages: i64,
    end_offset: i64,
    producer: String,
    consumers: Vec<ConsumerLag>,
    dead_letters: DeadLetters,
    error: Option<String>,
}

#[derive(Serialize)]
struct ConsumerLag {
    group: String,
    lag: i64,
    partitions: Vec<PartitionLag>,
}

#[derive(Serialize)]
struct PartitionLag {
    partition: i32,
    committed: Option<i64>,
    end: i64,
    lag: i64,
}

#[derive(Serialize)]
struct DeadLetters {
    topic: String,
    total: i64,
    pending: i64,
}

pub async fn overview(State(state): State<AppState>) -> Json<Overview> {
    let services = futures::future::join_all(
        state
            .services
            .iter()
            .map(|(name, url)| service_status(&state.http, name, url)),
    );
    let inspector = state.inspector.clone();
    let kafka = tokio::time::timeout(
        KAFKA_DEADLINE,
        tokio::task::spawn_blocking(move || pipeline(&inspector)),
    );
    let (services, kafka) = tokio::join!(services, kafka);

    // Deadline → blocking task → Kafka result.
    let topics = match kafka {
        Ok(Ok(Ok(topics))) => topics,
        Ok(Ok(Err(e))) => all_unavailable(&e.to_string()),
        Ok(Err(e)) => all_unavailable(&format!("Kafka query failed: {e}")),
        Err(_) => all_unavailable("Kafka did not respond in time"),
    };
    Json(Overview {
        generated_at: chrono::Utc::now().to_rfc3339(),
        services,
        topics,
    })
}

async fn service_status(http: &reqwest::Client, name: &str, url: &str) -> ServiceStatus {
    // /readyz answers 503 with the same JSON body when not ready, so read the body either way.
    let ready: Option<Value> = match http.get(format!("{url}/readyz")).send().await {
        Ok(response) => response.json().await.ok(),
        Err(_) => None,
    };
    let Some(ready) = ready else {
        return ServiceStatus {
            name: name.to_string(),
            status: "unreachable".into(),
            checks: Value::Object(Default::default()),
            outbox: None,
        };
    };
    let outbox = match http.get(format!("{url}/api/outbox")).send().await {
        Ok(response) if response.status().is_success() => response.json().await.ok(),
        _ => None,
    };
    ServiceStatus {
        name: name.to_string(),
        status: ready["status"].as_str().unwrap_or("unknown").to_string(),
        checks: ready["checks"].clone(),
        outbox,
    }
}

/// Blocking: queries the broker for every topic in the flow.
fn pipeline(inspector: &GroupInspector) -> Result<Vec<TopicStatus>, common_kafka::KafkaError> {
    FLOW.iter()
        .map(|(topic, producer, groups)| {
            let dead_letter_topic = topics::dead_letter(topic);
            let dead_letters = match inspector.positions(DLQ_GROUP, &dead_letter_topic) {
                Ok(p) => DeadLetters {
                    topic: dead_letter_topic,
                    total: p.iter().map(PartitionPosition::retained).sum(),
                    pending: p.iter().map(PartitionPosition::lag).sum(),
                },
                Err(_) => DeadLetters {
                    topic: dead_letter_topic,
                    total: 0,
                    pending: 0,
                },
            };

            let mut consumers = Vec::new();
            let mut watermarks = None;
            for group in groups.iter() {
                let positions = match inspector.positions(group, topic) {
                    Ok(p) => p,
                    Err(common_kafka::KafkaError::TopicNotFound(_)) => {
                        return Ok(missing(topic, producer, dead_letters));
                    }
                    Err(e) => return Err(e),
                };
                consumers.push(ConsumerLag {
                    group: group.to_string(),
                    lag: positions.iter().map(PartitionPosition::lag).sum(),
                    partitions: positions
                        .iter()
                        .map(|p| PartitionLag {
                            partition: p.partition,
                            committed: p.committed,
                            end: p.high,
                            lag: p.lag(),
                        })
                        .collect(),
                });
                watermarks.get_or_insert(positions);
            }
            let watermarks = match watermarks {
                Some(w) => w,
                None => match inspector.positions(OBSERVER_GROUP, topic) {
                    Ok(p) => p,
                    Err(common_kafka::KafkaError::TopicNotFound(_)) => {
                        return Ok(missing(topic, producer, dead_letters));
                    }
                    Err(e) => return Err(e),
                },
            };

            Ok(TopicStatus {
                name: topic.to_string(),
                partitions: watermarks.len(),
                messages: watermarks.iter().map(PartitionPosition::retained).sum(),
                end_offset: watermarks.iter().map(|p| p.high).sum(),
                producer: producer.to_string(),
                consumers,
                dead_letters,
                error: None,
            })
        })
        .collect()
}

fn all_unavailable(reason: &str) -> Vec<TopicStatus> {
    FLOW.iter()
        .map(|(topic, producer, _)| unavailable(topic, producer, reason))
        .collect()
}

fn missing(topic: &str, producer: &str, dead_letters: DeadLetters) -> TopicStatus {
    TopicStatus {
        dead_letters,
        ..unavailable(topic, producer, "topic does not exist (run the setup jobs)")
    }
}

fn unavailable(topic: &str, producer: &str, reason: &str) -> TopicStatus {
    TopicStatus {
        name: topic.to_string(),
        partitions: 0,
        messages: 0,
        end_offset: 0,
        producer: producer.to_string(),
        consumers: Vec::new(),
        dead_letters: DeadLetters {
            topic: topics::dead_letter(topic),
            total: 0,
            pending: 0,
        },
        error: Some(reason.to_string()),
    }
}
