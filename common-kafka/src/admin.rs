//! Topic administration: create topics from their declared specs (`common_events::topics`).

use std::collections::HashMap;
use std::time::Duration;

use common_error::error::{KafkaError, KafkaResult};
use common_events::topics::{Cleanup, TopicSpec};
use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, TopicReplication};
use rdkafka::client::DefaultClientContext;
use rdkafka::types::RDKafkaErrorCode;
use rdkafka::ClientConfig;

use crate::KafkaConfig;

const METADATA_TIMEOUT: Duration = Duration::from_secs(10);

/// How a declared topic compares with the broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicState {
    Missing,
    /// Exists with the declared partition count (or more).
    Ok {
        partitions: i32,
    },
    /// Exists with fewer partitions than declared.
    TooFewPartitions {
        partitions: i32,
    },
}

pub struct TopicAdmin {
    admin: AdminClient<DefaultClientContext>,
    config: KafkaConfig,
}

impl TopicAdmin {
    pub fn new(config: &KafkaConfig) -> KafkaResult<Self> {
        let admin = ClientConfig::new()
            .set("bootstrap.servers", &config.brokers)
            .create()
            .map_err(|e| KafkaError::ClientCreation(e.to_string()))?;
        Ok(Self {
            admin,
            config: config.clone(),
        })
    }

    /// Partition counts of every topic on the broker.
    pub fn existing_topics(&self) -> KafkaResult<HashMap<String, i32>> {
        let metadata = self
            .admin
            .inner()
            .fetch_metadata(None, METADATA_TIMEOUT)
            .map_err(|e| KafkaError::Timeout(e.to_string()))?;
        Ok(metadata
            .topics()
            .iter()
            .map(|t| (t.name().to_string(), t.partitions().len() as i32))
            .collect())
    }

    pub fn state(&self, specs: &[TopicSpec]) -> KafkaResult<Vec<(TopicSpec, TopicState)>> {
        let existing = self.existing_topics()?;
        Ok(specs
            .iter()
            .map(|spec| {
                let state = match existing.get(&spec.name) {
                    None => TopicState::Missing,
                    Some(&partitions) if partitions < spec.partitions => {
                        TopicState::TooFewPartitions { partitions }
                    }
                    Some(&partitions) => TopicState::Ok { partitions },
                };
                (spec.clone(), state)
            })
            .collect())
    }

    /// Create any of `specs` that don't exist yet. Returns the names created.
    ///
    /// Existing topics are never altered: in particular partitions are never added
    /// automatically, because that remaps keys to partitions and breaks per-key ordering for
    /// anything in flight. A topic with too few partitions is reported so a person can decide.
    pub async fn ensure_topics(&self, specs: &[TopicSpec]) -> KafkaResult<Vec<String>> {
        let mut missing = Vec::new();
        for (spec, state) in self.state(specs)? {
            match state {
                TopicState::Missing => missing.push(spec),
                TopicState::TooFewPartitions { partitions } => tracing::warn!(
                    topic = spec.name,
                    partitions,
                    declared = spec.partitions,
                    "Topic has fewer partitions than declared; not changing it automatically \
                     (adding partitions remaps keys). Recreate it or add partitions deliberately."
                ),
                TopicState::Ok { .. } => {}
            }
        }
        if missing.is_empty() {
            return Ok(Vec::new());
        }

        // NewTopic borrows its config values, so build the strings first.
        let configs: Vec<Vec<(&str, String)>> =
            missing.iter().map(|spec| self.topic_config(spec)).collect();
        let new_topics: Vec<NewTopic> = missing
            .iter()
            .zip(&configs)
            .map(|(spec, config)| {
                config.iter().fold(
                    NewTopic::new(
                        &spec.name,
                        spec.partitions,
                        TopicReplication::Fixed(self.config.replication_factor),
                    ),
                    |topic, (key, value)| topic.set(key, value),
                )
            })
            .collect();

        let results = self
            .admin
            .create_topics(&new_topics, &AdminOptions::new())
            .await
            .map_err(|e| KafkaError::ClientCreation(e.to_string()))?;

        let mut created = Vec::new();
        for result in results {
            match result {
                Ok(name) => {
                    tracing::info!(topic = name, "Created topic");
                    created.push(name);
                }
                // Another service created it in the meantime.
                Err((_, RDKafkaErrorCode::TopicAlreadyExists)) => {}
                Err((name, code)) => {
                    return Err(KafkaError::ClientCreation(format!(
                        "creating topic {name}: {code}"
                    )))
                }
            }
        }
        Ok(created)
    }

    fn topic_config(&self, spec: &TopicSpec) -> Vec<(&'static str, String)> {
        let mut config = vec![(
            "min.insync.replicas",
            self.config.min_insync_replicas().to_string(),
        )];
        match spec.cleanup {
            Cleanup::Compact => config.push(("cleanup.policy", "compact".into())),
            Cleanup::Delete { retention } => {
                config.push(("cleanup.policy", "delete".into()));
                config.push(("retention.ms", retention.as_millis().to_string()));
            }
        }
        config
    }
}
