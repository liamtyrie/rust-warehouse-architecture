//! Stow (put-away): consumes `ItemsReceived`, chooses bins, and publishes `ItemStowed`.
//!
//! The service runs its outbox relay in-process alongside the consumer. They only share the
//! database, so the relay could equally be split out into its own service like `inbound-relay`.

mod bins;
mod catalog;
mod handler;
mod model;

use catalog::ProductReplicaHandler;
use common_events::topics;
use common_kafka::{EventConsumer, EventProducer, KafkaConfig, TopicAdmin};
use common_layout::WarehouseConfig;
use common_outbox::{Outbox, OutboxRelay, RelayConfig};
use handler::StowHandler;
use mongodb::{bson::doc, IndexModel};
use tracing_subscriber::EnvFilter;

const DB_NAME: &str = "warehouse_stow";
const CONSUMER_GROUP: &str = "stow-service";
const CATALOG_CONSUMER_GROUP: &str = "stow-service.catalog";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    // Load and validate the site layout before touching anything else: a bad config should stop
    // the service at start-up, not half-way through stowing.
    let site = WarehouseConfig::from_env()?;
    let layout = site.bins()?;

    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    outbox.ensure_indexes().await?;

    let handler = StowHandler::new(outbox.clone());
    let report = bins::sync_layout(handler.bins(), handler.bays(), &layout).await?;
    handler.bins().create_indexes(bins::indexes()).await?;
    tracing::info!(
        site = site.site.id,
        bins = layout.len(),
        bays_with_limits = report.bays,
        usable_m3 = layout.iter().map(|b| b.usable_volume_mm3).sum::<i64>() / 1_000_000_000,
        added = report.added,
        updated = report.updated,
        deactivated = report.deactivated,
        unchanged = report.unchanged,
        "Bin layout synchronised"
    );
    db.collection::<model::StowedItem>("stowed_items")
        .create_indexes([
            IndexModel::builder().keys(doc! { "receipt_id": 1 }).build(),
            IndexModel::builder().keys(doc! { "sku": 1 }).build(),
        ])
        .await?;

    let products = handler.products().clone();
    let kafka = KafkaConfig::from_env();
    TopicAdmin::new(&kafka)?
        .ensure_topics(&topics::for_service(
            &[topics::ITEM_STOWED],
            &[topics::ITEMS_RECEIVED, topics::PRODUCT_DETAILS_CHANGED],
        ))
        .await?;

    // One producer (one connection) for the whole service. Clones share it: the relay
    // publishes ItemStowed through it, and both consumers dead-letter through it.
    let producer = EventProducer::new(&kafka)?;
    let relay = OutboxRelay::new(outbox, producer.clone(), RelayConfig::default());
    let consumer = EventConsumer::new(
        &kafka,
        topics::ITEMS_RECEIVED,
        CONSUMER_GROUP,
        Box::new(handler),
        producer.clone(),
    )?;

    // Keeps the local product copy current. Separate consumer group, so catalog updates are
    // never stuck behind a slow stow.
    let catalog_consumer = EventConsumer::new(
        &kafka,
        topics::PRODUCT_DETAILS_CHANGED,
        CATALOG_CONSUMER_GROUP,
        Box::new(ProductReplicaHandler::new(products)),
        producer,
    )?;

    tracing::info!(topic = topics::ITEMS_RECEIVED, "Stow service started");

    tokio::select! {
        result = consumer.start() => result?,
        result = catalog_consumer.start() => result?,
        _ = relay.run() => {}
        _ = tokio::signal::ctrl_c() => tracing::info!("Shutting down"),
    }
    Ok(())
}
