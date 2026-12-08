//! Places customer orders over HTTP, the way a website's checkout would.
//!
//! Products are chosen with a long-tail popularity curve (a few best sellers, many slow movers),
//! 1–3 lines per order, 1–2 units per line. Each order gets its id up front, so a retried
//! request can't create a duplicate.
//!
//! Environment:
//! - `ORDER_API`    order service base URL (default http://localhost:8096)
//! - `CATALOG_CSV`  products to choose from (default seed/products.csv)
//! - `ORDERS`       how many to place; 0 = until stopped (default 100)
//! - `RATE`         orders per second (default 5)

use std::time::Duration;

use csv::ReaderBuilder;
use rand::RngExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct Product {
    sku: u64,
}

/// Picks products by rank: the n-th product is ordered about 1/n as often as the first.
struct Popularity {
    skus: Vec<u64>,
    cumulative: Vec<f64>,
}

impl Popularity {
    fn new(skus: Vec<u64>) -> Self {
        let mut total = 0.0;
        let cumulative = (1..=skus.len())
            .map(|rank| {
                total += 1.0 / rank as f64;
                total
            })
            .collect();
        Self { skus, cumulative }
    }

    fn pick(&self, rng: &mut impl rand::Rng) -> u64 {
        let target = rng.random_range(0.0..*self.cumulative.last().unwrap_or(&1.0));
        let i = self.cumulative.partition_point(|c| *c < target);
        self.skus[i.min(self.skus.len() - 1)]
    }
}

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[tokio::main]
async fn main() -> Result<(), common_runtime::BoxError> {
    common_runtime::init_logging();
    let shutdown = common_runtime::shutdown_token();

    let api = std::env::var("ORDER_API").unwrap_or_else(|_| "http://localhost:8096".into());
    let csv_path = std::env::var("CATALOG_CSV")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../seed/products.csv").into());
    let orders: u64 = env_or("ORDERS", 100);
    let rate: f64 = env_or("RATE", 5.0_f64).max(0.01);

    let skus: Vec<u64> = ReaderBuilder::new()
        .from_path(&csv_path)?
        .deserialize::<Product>()
        .map(|p| p.map(|p| p.sku))
        .collect::<Result<_, _>>()?;
    if skus.is_empty() {
        return Err(format!("no products in {csv_path}").into());
    }
    let popularity = Popularity::new(skus);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!("{}/api/orders", api.trim_end_matches('/'));

    tracing::info!(url, orders, rate, "Placing orders");
    let mut ticker = tokio::time::interval(Duration::from_secs_f64(1.0 / rate));
    let (mut placed, mut failed) = (0_u64, 0_u64);
    let mut n = 0_u64;
    while orders == 0 || n < orders {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.cancelled() => {
                tracing::info!("Stopped early on shutdown request");
                break;
            }
        }
        n += 1;
        let body = {
            let mut rng = rand::rng();
            let lines: Vec<_> = (0..rng.random_range(1..=3))
                .map(|_| json!({ "sku": popularity.pick(&mut rng), "quantity": rng.random_range(1..=2) }))
                .collect();
            json!({
                "order_id": uuid::Uuid::new_v4().to_string(),
                "customer_id": format!("C{:06}", rng.random_range(0..100_000)),
                "lines": lines,
            })
        };
        if place(&http, &url, &body, &shutdown).await {
            placed += 1;
        } else {
            failed += 1;
        }
    }
    tracing::info!(placed, failed, "Done");
    Ok(())
}

/// POST one order, retrying transient failures with the same order id.
async fn place(
    http: &reqwest::Client,
    url: &str,
    body: &serde_json::Value,
    shutdown: &CancellationToken,
) -> bool {
    let order_id = body["order_id"].as_str().unwrap_or_default();
    for attempt in 1..=5_u32 {
        match http.post(url).json(body).send().await {
            Ok(r) if r.status().is_success() => {
                tracing::debug!(order_id, status = %r.status(), "Order placed");
                return true;
            }
            Ok(r) if r.status().is_client_error() && r.status() != StatusCode::CONFLICT => {
                let status = r.status();
                let text = r.text().await.unwrap_or_default();
                tracing::warn!(order_id, %status, "Order rejected: {text}");
                return false;
            }
            Ok(r) => tracing::warn!(order_id, attempt, status = %r.status(), "Retrying"),
            Err(e) => tracing::warn!(order_id, attempt, "Retrying: {e}"),
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(200 * 2_u64.pow(attempt))) => {}
            _ = shutdown.cancelled() => return false,
        }
    }
    false
}
