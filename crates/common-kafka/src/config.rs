/// Connection settings shared by producers, consumers and topic administration.
#[derive(Debug, Clone)]
pub struct KafkaConfig {
    pub brokers: String,
    /// How long a produce call waits for the broker to acknowledge delivery.
    pub timeout_ms: u64,
    /// How long a consumer keeps retrying a message whose handler fails with a retryable error
    /// (database down, write conflict...) before dead-lettering it. Long enough to ride out a
    /// MongoDB failover or a short outage, since dead-lettering one message lets later
    /// messages for the same key overtake it; short enough that a message that can never
    /// succeed doesn't hold its partition for good. `KAFKA_RETRY_MINUTES`, default 15.
    pub retry_for: std::time::Duration,
    /// Copies of each partition kept by the cluster. 1 for the single local broker; 3 is the
    /// usual production value, so one broker can fail without losing data or availability.
    pub replication_factor: i32,
}

impl KafkaConfig {
    /// Reads `KAFKA_BROKERS` (default `localhost:9092`), `KAFKA_REPLICATION_FACTOR` (default 1,
    /// matching the single broker in docker-compose) and `KAFKA_RETRY_MINUTES` (default 15).
    pub fn from_env() -> Self {
        Self {
            brokers: std::env::var("KAFKA_BROKERS").unwrap_or_else(|_| "localhost:9092".into()),
            timeout_ms: 5000,
            retry_for: std::time::Duration::from_secs(
                60 * std::env::var("KAFKA_RETRY_MINUTES")
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(15),
            ),
            replication_factor: std::env::var("KAFKA_REPLICATION_FACTOR")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
        }
    }

    /// With `acks=all`, a write succeeds only once this many replicas have it. One less than
    /// the replication factor (capped at 2) tolerates a broker outage without risking data loss.
    pub fn min_insync_replicas(&self) -> i32 {
        (self.replication_factor - 1).clamp(1, 2)
    }
}

impl Default for KafkaConfig {
    fn default() -> Self {
        Self::from_env()
    }
}
