//! Read-only HTTP API for dashboards: browse the product catalog.

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use common_events::catalog::{Dimensions, Temperature};
use common_events::Sku;
use common_outbox::{Outbox, OutboxStats};
use common_runtime::api::{regex_escape, ApiResult, ListParams};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, Document};
use mongodb::Database;
use serde::Serialize;

use crate::Product;

pub fn routes(db: Database) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox))
        .route("/api/products", get(products))
        .with_state(db)
}

async fn outbox(State(db): State<Database>) -> ApiResult<OutboxStats> {
    Ok(Json(Outbox::new(db).stats().await?))
}

#[derive(Serialize)]
struct ProductRow {
    sku: Sku,
    version: u64,
    name: String,
    brand: Option<String>,
    model: Option<String>,
    variant: Option<String>,
    ean: Option<String>,
    dimensions: Dimensions,
    weight_g: u32,
    temperature: Temperature,
    hazmat_class: Option<String>,
    fragile: bool,
    category: Option<String>,
}

#[derive(Serialize)]
struct ProductPage {
    total: u64,
    items: Vec<ProductRow>,
}

/// Products by SKU. `q` matches a name, brand or model (case-insensitive substring), or an
/// exact SKU or barcode.
async fn products(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<ProductPage> {
    let filter: Document = match params.query() {
        None => doc! {},
        Some(q) => {
            let text = doc! { "$regex": regex_escape(q), "$options": "i" };
            doc! { "$or": [
                { "name": text.clone() },
                { "brand": text.clone() },
                { "model": text },
                { "_id": q.to_ascii_uppercase() },
                { "ean": q },
            ] }
        }
    };
    let products = db.collection::<Product>("products");
    let total = products.count_documents(filter.clone()).await?;
    let items: Vec<Product> = products
        .find(filter)
        .sort(doc! { "_id": 1 })
        .limit(params.limit(50))
        .await?
        .try_collect()
        .await?;
    Ok(Json(ProductPage {
        total,
        items: items
            .into_iter()
            .map(|p| ProductRow {
                sku: p.sku,
                version: p.version,
                name: p.name,
                brand: p.brand,
                model: p.model,
                variant: p.variant,
                ean: p.ean,
                dimensions: p.dimensions,
                weight_g: p.weight_g,
                temperature: p.temperature,
                hazmat_class: p.hazmat_class,
                fragile: p.fragile,
                category: p.category,
            })
            .collect(),
    }))
}
