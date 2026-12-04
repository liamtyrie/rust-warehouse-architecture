/// Connection settings shared by producers, consumers and topic administration.
#[derive(Debug, Clone)]
pub struct KafkaConfig {
    pub brokers: String,
    /// How long a produce call waits for the broker to acknowledge delivery.
    pub timeout_ms: u64,
    /// How many times a consumer retries a failing message before dead-lettering it.
    pub max_retries: u32,
    /// Copies of each partition kept by the cluster. 1 for the single local broker; 3 is the
    /// usual production value, so one broker can fail without losing data or availability.
    pub replication_factor: i32,
}

impl KafkaConfig {
    /// Reads `KAFKA_BROKERS` (default `localhost:9092`) and `KAFKA_REPLICATION_FACTOR`
    /// (default 1, matching the single broker in docker-compose).
    pub fn from_env() -> Self {
        Self {
            brokers: std::env::var("KAFKA_BROKERS").unwrap_or_else(|_| "localhost:9092".into()),
            timeout_ms: 5000,
            max_retries: 10,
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
