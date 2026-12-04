//! Inventory: the system of record for how much of each SKU is where.
//!
//! Consumes stock movements (currently `ItemStowed`), maintains per-bin and per-SKU balances plus
//! an append-only ledger, and publishes `StockLevelChanged` for downstream services (allocation,
//! dashboards). As with stow, the outbox relay runs in-process.

mod handler;
mod model;

use common_events::topics;
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use handler::InventoryHandler;
use model::{BinStock, LedgerEntry};
use mongodb::{bson::doc, IndexModel};
use tracing_subscriber::EnvFilter;

const DB_NAME: &str = "warehouse_inventory";
const CONSUMER_GROUP: &str = "inventory-service";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    outbox.ensure_indexes().await?;

    db.collection::<BinStock>("bin_stock")
        .create_indexes([
            IndexModel::builder().keys(doc! { "sku": 1 }).build(),
            IndexModel::builder().keys(doc! { "bin_id": 1 }).build(),
        ])
        .await?;
    db.collection::<LedgerEntry>("ledger")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "sku": 1, "occurred_at": 1 })
                .build(),
        )
        .await?;

    let kafka = KafkaConfig::from_env();
    TopicAdmin::new(&kafka)?
        .ensure_topics(&topics::for_service(
            &[topics::STOCK_LEVEL_CHANGED],
            &[topics::ITEM_STOWED],
        ))
        .await?;

    // One producer for the service, shared by the relay and the consumer's dead-lettering.
    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox.clone(), producer.clone(), RelayConfig::default());
    let consumer = EventConsumer::new(
        &kafka,
        topics::ITEM_STOWED,
        CONSUMER_GROUP,
        Box::new(InventoryHandler::new(outbox)),
        producer,
    )?;

    tracing::info!(topic = topics::ITEM_STOWED, "Inventory service started");

    tokio::select! {
        result = consumer.start() => result?,
        _ = relay.run() => {}
        _ = tokio::signal::ctrl_c() => tracing::info!("Shutting down"),
    }
    Ok(())
}
