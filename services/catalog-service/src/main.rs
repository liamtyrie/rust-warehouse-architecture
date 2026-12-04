//! Catalog: the system of record for what each product *is* — dimensions, weight and handling
//! attributes. Other services never call it; they keep their own copy from the
//! `ProductDetailsChanged` events it publishes.
//!
//! For now the catalog is loaded from a CSV on start-up (standing in for a vendor feed or an
//! admin UI). Loading is a sync: new products are registered, changed products get a new
//! version, unchanged products publish nothing. The outbox relay then runs until shutdown.
//!
//! Environment:
//! - `CATALOG_CSV`  path to the product file (default: seed/products.csv)

use std::collections::HashMap;

use common_events::{
    catalog::{Dimensions, ProductDetailsChanged, Temperature},
    EventEnvelope,
};
use common_kafka::{EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, OutboxResult, RelayConfig};
use futures_util::TryStreamExt;
use mongodb::{bson::DateTime, Collection};
use serde::{Deserialize, Serialize};
use tracing_subscriber::EnvFilter;

const DB_NAME: &str = "warehouse_catalog";

/// One line of the product feed.
#[derive(Debug, Deserialize)]
struct ProductRow {
    sku: u64,
    name: String,
    length_mm: u32,
    width_mm: u32,
    height_mm: u32,
    weight_g: u32,
    temperature: Temperature,
    hazmat_class: Option<String>,
    fragile: bool,
}

/// A product as stored by the catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Product {
    #[serde(rename = "_id")]
    sku: u64,
    version: u64,
    name: String,
    dimensions: Dimensions,
    weight_g: u32,
    temperature: Temperature,
    hazmat_class: Option<String>,
    fragile: bool,
    updated_at: DateTime,
}

impl Product {
    fn from_row(row: ProductRow, version: u64) -> Self {
        Self {
            sku: row.sku,
            version,
            name: row.name,
            dimensions: Dimensions {
                length_mm: row.length_mm,
                width_mm: row.width_mm,
                height_mm: row.height_mm,
            },
            weight_g: row.weight_g,
            temperature: row.temperature,
            hazmat_class: row.hazmat_class.filter(|c| !c.trim().is_empty()),
            fragile: row.fragile,
            updated_at: DateTime::now(),
        }
    }

    /// Whether anything a consumer cares about differs (ignores version and timestamps).
    fn same_details(&self, other: &Product) -> bool {
        self.name == other.name
            && self.dimensions == other.dimensions
            && self.weight_g == other.weight_g
            && self.temperature == other.temperature
            && self.hazmat_class == other.hazmat_class
            && self.fragile == other.fragile
    }

    fn to_event(&self) -> ProductDetailsChanged {
        ProductDetailsChanged {
            sku: self.sku,
            version: self.version,
            name: self.name.clone(),
            dimensions: self.dimensions,
            weight_g: self.weight_g,
            temperature: self.temperature,
            hazmat_class: self.hazmat_class.clone(),
            fragile: self.fragile,
        }
    }
}

fn validate(row: &ProductRow) -> Result<(), String> {
    if row.length_mm == 0 || row.width_mm == 0 || row.height_mm == 0 {
        return Err("dimensions must be greater than zero".into());
    }
    if row.weight_g == 0 {
        return Err("weight must be greater than zero".into());
    }
    if row.name.trim().is_empty() {
        return Err("name is empty".into());
    }
    Ok(())
}

#[derive(Debug, Default)]
struct SyncReport {
    registered: usize,
    updated: usize,
    unchanged: usize,
    invalid: usize,
}

async fn sync_catalog(
    outbox: &Outbox,
    products: &Collection<Product>,
    csv_path: &str,
) -> Result<SyncReport, Box<dyn std::error::Error>> {
    let existing: HashMap<u64, Product> = products
        .find(Default::default())
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|p| (p.sku, p))
        .collect();

    let mut report = SyncReport::default();
    let mut reader = csv::Reader::from_path(csv_path)?;

    for (line, row) in reader.deserialize::<ProductRow>().enumerate() {
        let row = match row {
            Ok(row) => row,
            Err(e) => {
                tracing::warn!(line = line + 2, "Skipping unreadable product row: {e}");
                report.invalid += 1;
                continue;
            }
        };
        if let Err(reason) = validate(&row) {
            tracing::warn!(sku = row.sku, "Skipping invalid product: {reason}");
            report.invalid += 1;
            continue;
        }

        let current = existing.get(&row.sku);
        let next_version = current.map_or(1, |p| p.version + 1);
        let product = Product::from_row(row, next_version);

        match current {
            Some(current) if current.same_details(&product) => report.unchanged += 1,
            Some(_) => {
                save(outbox, products, &product).await?;
                report.updated += 1;
            }
            None => {
                save(outbox, products, &product).await?;
                report.registered += 1;
            }
        }
    }

    Ok(report)
}

/// Store the product and its event together.
async fn save(
    outbox: &Outbox,
    products: &Collection<Product>,
    product: &Product,
) -> OutboxResult<()> {
    let mut uow = outbox.begin().await?;
    products
        .replace_one(mongodb::bson::doc! { "_id": product.sku as i64 }, product)
        .upsert(true)
        .session(uow.session())
        .await?;
    uow.publish(&EventEnvelope::new(product.to_event())).await?;
    uow.commit().await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    outbox.ensure_indexes().await?;
    let products: Collection<Product> = db.collection("products");

    let csv_path = std::env::var("CATALOG_CSV")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../seed/products.csv").into());
    let report = sync_catalog(&outbox, &products, &csv_path).await?;
    tracing::info!(
        registered = report.registered,
        updated = report.updated,
        unchanged = report.unchanged,
        invalid = report.invalid,
        "Catalog synchronised"
    );

    let kafka = KafkaConfig::from_env();
    TopicAdmin::new(&kafka)?
        .ensure_topics(&common_events::topics::for_service(
            &[common_events::topics::PRODUCT_DETAILS_CHANGED],
            &[],
        ))
        .await?;
    let relay = OutboxRelay::new(outbox, EventProducer::new(&kafka)?, RelayConfig::default());
    tokio::select! {
        _ = relay.run() => {}
        _ = tokio::signal::ctrl_c() => tracing::info!("Shutting down"),
    }
    Ok(())
}
