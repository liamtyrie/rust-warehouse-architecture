//! Ready-made dependency checks for [`crate::Health::watch`].

use std::sync::Arc;
use std::time::Duration;

use common_kafka::{KafkaConfig, TopicAdmin};
use futures::future::BoxFuture;
use mongodb::{bson::doc, Database};

pub const INTERVAL: Duration = Duration::from_secs(10);

/// MongoDB answers a ping.
pub fn mongo(db: Database) -> impl Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync {
    move || {
        let db = db.clone();
        Box::pin(async move {
            db.run_command(doc! { "ping": 1 })
                .await
                .map(|_| ())
                .map_err(|e| format!("mongodb: {e}"))
        })
    }
}

/// Kafka answers a metadata request and every topic the service needs exists.
pub fn kafka(
    config: &KafkaConfig,
    required_topics: Vec<String>,
) -> Result<impl Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync, String> {
    let admin = Arc::new(TopicAdmin::new(config).map_err(|e| e.to_string())?);
    let required = Arc::new(required_topics);
    Ok(move || {
        let admin = admin.clone();
        let required = required.clone();
        Box::pin(async move {
            // Metadata requests block, so keep them off the async workers.
            let existing = tokio::task::spawn_blocking(move || admin.existing_topics())
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("kafka: {e}"))?;
            let missing: Vec<&String> = required
                .iter()
                .filter(|t| !existing.contains_key(*t))
                .collect();
            if missing.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "kafka: missing topics {missing:?} (has setup run?)"
                ))
            }
        }) as BoxFuture<'static, Result<(), String>>
    })
}
