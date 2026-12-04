use thiserror::Error;

#[derive(Debug, Error)]
pub enum OutboxError {
    #[error("MongoDB error: {0}")]
    Mongo(#[from] mongodb::error::Error),
    #[error("Failed to serialise event: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl OutboxError {
    /// True when MongoDB says the whole transaction can safely be retried from the start
    /// (e.g. a write conflict with a concurrent transaction).
    pub fn is_transient(&self) -> bool {
        match self {
            OutboxError::Mongo(e) => {
                e.contains_label(mongodb::error::TRANSIENT_TRANSACTION_ERROR)
                    || e.contains_label(mongodb::error::RETRYABLE_WRITE_ERROR)
            }
            OutboxError::Serialization(_) => false,
        }
    }
}

pub type OutboxResult<T> = Result<T, OutboxError>;
