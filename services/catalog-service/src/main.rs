//! Catalog: the system of record for what each product *is* — dimensions, weight and handling
//! attributes. Other services never call it; they keep their own copy from the
//! `ProductDetailsChanged` events it publishes.
//!
//! Subcommands (so start-up work can run as one-off Kubernetes Jobs, not in every replica):
//! - `setup`: indexes and Kafka topics.
//! - `import`: load the product feed (a CSV, standing in for a vendor feed or an admin UI). New
//!   products are registered, changed ones get a new version, unchanged ones publish nothing.
//! - `run` (default): publish catalog events via the outbox relay until shut down.
//!
//! Environment: `CATALOG_CSV` (product file), `HEALTH_PORT` (default 8091), plus the usual
//! `MONGODB_URI`, `KAFKA_BROKERS`, `LOG_FORMAT`, `RUST_LOG`.

use common_events::Sku;
mod api;

use std::collections::{HashMap, HashSet};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use common_events::topics::{self, TopicSpec};
use common_events::{
    catalog::{Dimensions, ProductDetailsChanged, Temperature},
    EventEnvelope,
};
use common_kafka::{EventProducer, KafkaConfig, TopicAdmin};
use common_outbox::{Outbox, OutboxRelay, OutboxResult, RelayConfig};
use common_runtime::{
    checks, health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use futures_util::TryStreamExt;
use mongodb::{bson::DateTime, Collection};
use serde::{Deserialize, Serialize};

const DB_NAME: &str = "warehouse_catalog";

/// One line of the product feed.
#[derive(Debug, Deserialize)]
struct ProductRow {
    sku: Sku,
    /// Make, model and variant (storage, colour, size); any may be blank.
    #[serde(default)]
    brand: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    variant: Option<String>,
    /// EAN-13 barcode; blank if unknown.
    #[serde(default)]
    ean: Option<String>,
    /// Full display name, e.g. "Apple iPhone 16 Pro 256GB Desert Titanium".
    name: String,
    length_mm: u32,
    width_mm: u32,
    height_mm: u32,
    weight_g: u32,
    temperature: Temperature,
    hazmat_class: Option<String>,
    fragile: bool,
    /// e.g. `large_appliance`; blank for none.
    #[serde(default)]
    category: Option<String>,
}

/// A product as stored by the catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Product {
    #[serde(rename = "_id")]
    sku: Sku,
    version: u64,
    name: String,
    #[serde(default)]
    brand: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    ean: Option<String>,
    dimensions: Dimensions,
    weight_g: u32,
    temperature: Temperature,
    hazmat_class: Option<String>,
    fragile: bool,
    #[serde(default)]
    category: Option<String>,
    updated_at: DateTime,
}

impl Product {
    fn from_row(row: ProductRow, version: u64) -> Self {
        Self {
            sku: row.sku,
            version,
            name: row.name.trim().to_string(),
            brand: text(row.brand),
            model: text(row.model),
            variant: text(row.variant),
            ean: text(row.ean),
            dimensions: Dimensions {
                length_mm: row.length_mm,
                width_mm: row.width_mm,
                height_mm: row.height_mm,
            },
            weight_g: row.weight_g,
            temperature: row.temperature,
            hazmat_class: text(row.hazmat_class),
            fragile: row.fragile,
            category: text(row.category),
            updated_at: DateTime::now(),
        }
    }

    /// Whether anything a consumer cares about differs (ignores version and timestamps).
    fn same_details(&self, other: &Product) -> bool {
        self.name == other.name
            && self.brand == other.brand
            && self.model == other.model
            && self.variant == other.variant
            && self.ean == other.ean
            && self.dimensions == other.dimensions
            && self.weight_g == other.weight_g
            && self.temperature == other.temperature
            && self.hazmat_class == other.hazmat_class
            && self.fragile == other.fragile
            && self.category == other.category
    }

    fn to_event(&self) -> ProductDetailsChanged {
        ProductDetailsChanged {
            sku: self.sku,
            version: self.version,
            name: self.name.clone(),
            brand: self.brand.clone(),
            model: self.model.clone(),
            variant: self.variant.clone(),
            ean: self.ean.clone(),
            dimensions: self.dimensions,
            weight_g: self.weight_g,
            temperature: self.temperature,
            hazmat_class: self.hazmat_class.clone(),
            fragile: self.fragile,
            category: self.category.clone(),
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
    if let Some(ean) = text(row.ean.clone()) {
        if !valid_ean13(&ean) {
            return Err(format!("{ean} is not a valid EAN-13 barcode"));
        }
    }
    Ok(())
}

/// A trimmed value, or `None` for a blank one.
fn text(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 13 digits whose last is the GS1 check digit: weights 1 and 3 alternating from the left.
fn valid_ean13(ean: &str) -> bool {
    let digits: Vec<u32> = ean.chars().filter_map(|c| c.to_digit(10)).collect();
    if digits.len() != 13 || ean.len() != 13 {
        return false;
    }
    let sum: u32 = digits[..12]
        .iter()
        .enumerate()
        .map(|(i, d)| if i % 2 == 0 { *d } else { d * 3 })
        .sum();
    (10 - sum % 10) % 10 == digits[12]
}

#[derive(Debug, Default)]
struct SyncReport {
    registered: usize,
    updated: usize,
    unchanged: usize,
    invalid: usize,
    /// Rows for a SKU an earlier row in the same file already gave.
    duplicates: usize,
}

async fn sync_catalog(
    outbox: &Outbox,
    products: &Collection<Product>,
    csv_path: &str,
) -> Result<SyncReport, BoxError> {
    let existing: HashMap<Sku, Product> = products
        .find(Default::default())
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|p| (p.sku, p))
        .collect();

    let mut report = SyncReport::default();
    let mut reader = csv::Reader::from_path(csv_path)?;
    let mut seen = HashSet::new();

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
            tracing::warn!(sku = %row.sku, "Skipping invalid product: {reason}");
            report.invalid += 1;
            continue;
        }
        // Two rows for one SKU would both become the same new version, and the services
        // holding copies would keep whichever they saw first. The first row in the file wins.
        if !seen.insert(row.sku) {
            tracing::warn!(
                sku = %row.sku,
                line = line + 2,
                "Skipping a second row for the same SKU; the first one is used"
            );
            report.duplicates += 1;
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
        .replace_one(mongodb::bson::doc! { "_id": product.sku }, product)
        .upsert(true)
        .session(uow.session())
        .await?;
    uow.publish(&EventEnvelope::new(product.to_event())).await?;
    uow.commit().await
}

#[derive(Parser)]
#[command(about = "Product catalog: master data for every SKU")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create indexes and Kafka topics. Idempotent; run before `run` (a Kubernetes Job).
    Setup,
    /// Load the product feed: register new products, version changed ones.
    Import {
        /// Product CSV (default: `CATALOG_CSV`, else seed/products.csv).
        #[arg(long)]
        csv: Option<String>,
    },
    /// Publish catalog events until shut down (the default).
    Run,
}

const HEALTH_PORT: u16 = 8091;

#[tokio::main]
async fn main() -> ExitCode {
    common_runtime::init_logging();
    let result = match Cli::parse().command.unwrap_or(Command::Run) {
        Command::Setup => setup().await,
        Command::Import { csv } => import(csv).await,
        Command::Run => run().await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn produces() -> Vec<TopicSpec> {
    topics::for_service(&[topics::PRODUCT_DETAILS_CHANGED], &[])
}

async fn setup() -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    Outbox::new(db).ensure_indexes().await?;
    TopicAdmin::new(&KafkaConfig::from_env())?
        .ensure_topics(&produces())
        .await?;
    tracing::info!("Setup complete");
    Ok(())
}

async fn import(csv: Option<String>) -> Result<(), BoxError> {
    let db = common_outbox::connect(DB_NAME).await?;
    let outbox = Outbox::new(db.clone());
    let products: Collection<Product> = db.collection("products");

    let csv_path = csv
        .or_else(|| std::env::var("CATALOG_CSV").ok())
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/../../seed/products.csv").into());
    let report = sync_catalog(&outbox, &products, &csv_path).await?;
    tracing::info!(
        registered = report.registered,
        updated = report.updated,
        unchanged = report.unchanged,
        invalid = report.invalid,
        duplicates = report.duplicates,
        "Catalog synchronised (events will be published by the running service)"
    );
    Ok(())
}

async fn run() -> Result<(), BoxError> {
    let shutdown = shutdown_token();
    let db = common_outbox::connect(DB_NAME).await?;
    let kafka = KafkaConfig::from_env();
    let relay = OutboxRelay::new(
        Outbox::new(db.clone()),
        EventProducer::new(&kafka)?,
        RelayConfig::default(),
    );

    let health = Health::new("catalog-service");
    health.watch(
        "mongodb",
        checks::INTERVAL,
        &shutdown,
        checks::mongo(db.clone()),
    );
    health.watch(
        "kafka",
        checks::INTERVAL,
        &shutdown,
        checks::kafka(&kafka, produces().into_iter().map(|t| t.name).collect())?,
    );
    health.mark_started();

    run_components(
        &shutdown,
        vec![
            Component::new(
                "health",
                health.serve_with(
                    api::routes(db),
                    port_from_env(HEALTH_PORT),
                    shutdown.clone(),
                ),
            ),
            Component::new("outbox relay", async {
                relay.run(&shutdown).await;
                Ok::<_, BoxError>(())
            }),
        ],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_ean_check_digit() {
        assert!(valid_ean13("4006381333931"));
        assert!(valid_ean13("5000112637922"));
        assert!(!valid_ean13("4006381333932"));
        assert!(!valid_ean13("400638133393"));
        assert!(!valid_ean13("40063813339３1"));
    }
}
