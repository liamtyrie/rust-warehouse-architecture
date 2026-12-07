use thiserror::Error;

#[derive(Debug, Error)]
pub enum KafkaError {
    #[error("Failed to create Kafka Client: {0}")]
    ClientCreation(String),
    #[error("Failed to send message: {0}")]
    MessageSend(String),
    #[error("Message delivery failed: {0}")]
    MessageDelivery(String),
    #[error("Failed to Deserialize message: {0}")]
    Deserialization(#[from] serde_json::Error),
    #[error("Connection timeout: {0}")]
    Timeout(String),
    #[error("topic {0} does not exist")]
    TopicNotFound(String),
    /// A handler failed for a reason that may succeed on retry (database down, write conflict...).
    #[error("Handler failed: {0}")]
    Handler(String),
    /// A handler failed for a reason that will never succeed on retry (bad data, broken invariant).
    #[error("Handler rejected message: {0}")]
    Rejected(String),
}

impl KafkaError {
    /// Whether retrying the same message could plausibly succeed. Non-retryable failures go
    /// straight to the dead-letter topic.
    pub fn is_retryable(&self) -> bool {
        !matches!(
            self,
            KafkaError::Deserialization(_) | KafkaError::Rejected(_)
        )
    }
}

pub type KafkaResult<T> = Result<T, KafkaError>;
