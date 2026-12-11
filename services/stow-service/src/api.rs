//! Read-only HTTP API for dashboards: how full the building is, and recent put-aways. The stow
//! station's routes are in [`crate::station`].

use common_events::Sku;
use std::collections::BTreeMap;

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use common_outbox::{Outbox, OutboxStats};
use common_runtime::api::{iso, ApiResult, ListParams};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, Document};
use mongodb::Database;
use serde::Serialize;

use crate::model::StowedItem;

pub fn routes(db: Database) -> Router {
    Router::new()
        .route("/api/outbox", get(outbox))
        .route("/api/storage", get(storage))
        .route("/api/stowed/recent", get(recent))
        .with_state(db)
}

async fn outbox(State(db): State<Database>) -> ApiResult<OutboxStats> {
    Ok(Json(Outbox::new(db).stats().await?))
}

#[derive(Serialize, Default, Clone)]
struct Utilisation {
    bins: i64,
    occupied_bins: i64,
    used_volume_m3: f64,
    usable_volume_m3: f64,
    used_weight_kg: f64,
    max_weight_kg: f64,
}

impl Utilisation {
    fn add(&mut self, other: &Utilisation) {
        self.bins += other.bins;
        self.occupied_bins += other.occupied_bins;
        self.used_volume_m3 += other.used_volume_m3;
        self.usable_volume_m3 += other.usable_volume_m3;
        self.used_weight_kg += other.used_weight_kg;
        self.max_weight_kg += other.max_weight_kg;
    }
}

#[derive(Serialize)]
struct Zone {
    zone: String,
    location_types: Vec<String>,
    #[serde(flatten)]
    utilisation: Utilisation,
}

#[derive(Serialize)]
struct Floor {
    floor: String,
    totals: Utilisation,
    zones: Vec<Zone>,
}

#[derive(Serialize)]
struct Storage {
    totals: Utilisation,
    floors: Vec<Floor>,
}

/// Utilisation of active bins, by floor and zone.
async fn storage(State(db): State<Database>) -> ApiResult<Storage> {
    let mut cursor = db
        .collection::<Document>("bins")
        .aggregate([
            doc! { "$match": { "active": true } },
            doc! { "$group": {
                "_id": { "floor": "$spec.floor", "zone": "$spec.zone" },
                "bins": { "$sum": 1 },
                "occupied_bins": { "$sum": { "$cond": [{ "$gt": ["$used_volume_mm3", 0] }, 1, 0] } },
                "used_volume": { "$sum": "$used_volume_mm3" },
                "usable_volume": { "$sum": "$spec.usable_volume_mm3" },
                "used_weight": { "$sum": "$used_weight_g" },
                "max_weight": { "$sum": "$spec.max_weight_g" },
                "location_types": { "$addToSet": "$spec.location_type" },
            } },
        ])
        .await?;

    let number = |d: &Document, key: &str| -> f64 {
        d.get(key)
            .and_then(|v| {
                v.as_i64()
                    .or(v.as_i32().map(i64::from))
                    .map(|n| n as f64)
                    .or(v.as_f64())
            })
            .unwrap_or(0.0)
    };
    let mut floors: BTreeMap<String, Vec<Zone>> = BTreeMap::new();
    while let Some(d) = cursor.try_next().await? {
        let id = d.get_document("_id")?;
        let mut location_types: Vec<String> = d
            .get_array("location_types")?
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        location_types.sort();
        floors
            .entry(id.get_str("floor")?.to_string())
            .or_default()
            .push(Zone {
                zone: id.get_str("zone")?.to_string(),
                location_types,
                utilisation: Utilisation {
                    bins: number(&d, "bins") as i64,
                    occupied_bins: number(&d, "occupied_bins") as i64,
                    used_volume_m3: number(&d, "used_volume") / 1e9,
                    usable_volume_m3: number(&d, "usable_volume") / 1e9,
                    used_weight_kg: number(&d, "used_weight") / 1e3,
                    max_weight_kg: number(&d, "max_weight") / 1e3,
                },
            });
    }

    let mut totals = Utilisation::default();
    let floors = floors
        .into_iter()
        .map(|(floor, mut zones)| {
            zones.sort_by(|a, b| a.zone.cmp(&b.zone));
            let mut floor_totals = Utilisation::default();
            for zone in &zones {
                floor_totals.add(&zone.utilisation);
            }
            totals.add(&floor_totals);
            Floor {
                floor,
                totals: floor_totals,
                zones,
            }
        })
        .collect();
    Ok(Json(Storage { totals, floors }))
}

#[derive(Serialize)]
struct StowedRow {
    stow_id: String,
    receipt_id: String,
    sku: Sku,
    quantity: u32,
    bin_id: String,
    stowed_at: String,
    stower_id: Option<String>,
    tote_id: Option<String>,
}

async fn recent(
    State(db): State<Database>,
    Query(params): Query<ListParams>,
) -> ApiResult<Vec<StowedRow>> {
    let items: Vec<StowedItem> = db
        .collection::<StowedItem>("stowed_items")
        .find(doc! {})
        .sort(doc! { "stowed_at": -1 })
        .limit(params.limit(20))
        .await?
        .try_collect()
        .await?;
    Ok(Json(
        items
            .into_iter()
            .map(|i| StowedRow {
                stow_id: i.stow_id,
                receipt_id: i.receipt_id,
                sku: i.sku,
                quantity: i.quantity,
                bin_id: i.bin_id,
                stowed_at: iso(i.stowed_at),
                stower_id: i.stower_id,
                tote_id: i.tote_id,
            })
            .collect(),
    ))
}
