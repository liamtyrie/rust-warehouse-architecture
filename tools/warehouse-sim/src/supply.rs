//! Supply: suppliers sending what's selling. Each product's demand (units a day) comes from
//! the order model; a product is reordered when its stock on the shelves plus what's already
//! on its way falls below `inbound.reorder_days` of demand, up to `inbound.target_days`.
//! `warehouse-sim restock` stocks an empty building as if it had been running a while: each
//! product somewhere between its reorder level and its target, so reorders start straight away
//! and keep coming.

use common_events::Sku;
use std::collections::HashMap;

use rand::RngExt;
use serde::Deserialize;
use serde_json::json;

use crate::outbound::Popularity;
use crate::sim::{Api, Reply};

#[derive(Deserialize)]
struct InFlightRow {
    sku: Sku,
    units: i64,
}

/// Units suppliers have sent that aren't on a shelf yet, per sku, as the building has them:
/// cases not yet received (inbound) plus units waiting in totes (stow, including any Problem
/// Solve sent back). Read fresh each time, so a restarted simulation doesn't order again what's
/// already coming, and restowed units aren't counted twice. Damaged or lost units drop out and
/// get reordered.
pub async fn on_the_way(api: &Api, inbound: &str, stow: &str) -> Result<HashMap<Sku, u32>, String> {
    let mut totals: HashMap<Sku, u32> = HashMap::new();
    for (what, url) in [
        ("cases in flight", format!("{inbound}/api/cases/in-flight")),
        (
            "totes in flight",
            format!("{stow}/api/stow-totes/in-flight"),
        ),
    ] {
        let rows: Vec<InFlightRow> = match api.get(&url).await {
            Reply::Ok(rows) => rows,
            other => return Err(describe(what, other)),
        };
        for row in rows {
            *totals.entry(row.sku).or_default() += row.units.max(0) as u32;
        }
    }
    Ok(totals)
}

#[derive(Deserialize)]
struct StockRow {
    sku: Sku,
    on_hand: i64,
    reserved: i64,
}

#[derive(Deserialize)]
struct Backorder {
    lines: Vec<BackorderLine>,
}

#[derive(Deserialize)]
struct BackorderLine {
    sku: Sku,
    quantity: i64,
}

/// Units available to sell, per sku: on the shelves, less what's reserved and what customers
/// are already waiting for.
pub async fn available(api: &Api, inventory: &str) -> Result<HashMap<Sku, i64>, String> {
    let rows: Vec<StockRow> = match api.get(&format!("{inventory}/api/stock?limit=500")).await {
        Reply::Ok(rows) => rows,
        other => return Err(describe("stock", other)),
    };
    let waiting: Vec<Backorder> = match api
        .get(&format!("{inventory}/api/backorders?limit=500"))
        .await
    {
        Reply::Ok(rows) => rows,
        other => return Err(describe("backorders", other)),
    };
    let mut available: HashMap<Sku, i64> = rows
        .into_iter()
        .map(|r| (r.sku, r.on_hand - r.reserved))
        .collect();
    for line in waiting.iter().flat_map(|b| &b.lines) {
        *available.entry(line.sku).or_default() -= line.quantity;
    }
    Ok(available)
}

fn describe<T>(what: &str, reply: Reply<T>) -> String {
    match reply {
        Reply::Refused(status, m) => format!("{what}: {status} {m}"),
        Reply::Failed(m) => format!("{what}: {m}"),
        Reply::Ok(_) | Reply::Nothing => format!("{what}: empty reply"),
    }
}

/// A supplier's delivery: the products most in need of stock, each topped up to `target_days`
/// in whole cases, up to `max_cases`. Empty if nothing needs ordering.
#[allow(clippy::too_many_arguments)]
pub fn order(
    popularity: &Popularity,
    available: &HashMap<Sku, i64>,
    on_the_way: &HashMap<Sku, u32>,
    reorder_days: f64,
    target_days: f64,
    max_products: usize,
    max_cases: u32,
    case_size: impl Fn(Sku) -> u32,
) -> Vec<(Sku, u32, u32)> {
    // (days of cover, sku, units short of target)
    let mut low: Vec<(f64, Sku, f64)> = popularity
        .demand()
        .iter()
        .filter(|(_, per_day)| *per_day > 0.0)
        .filter_map(|&(sku, per_day)| {
            let position = available.get(&sku).copied().unwrap_or(0) as f64
                + f64::from(on_the_way.get(&sku).copied().unwrap_or(0));
            let cover = position / per_day;
            (cover < reorder_days).then_some((cover, sku, target_days * per_day - position))
        })
        .collect();
    low.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut cases_left = max_cases;
    let mut lines = Vec::new();
    for (_, sku, short) in low.into_iter().take(max_products) {
        if cases_left == 0 {
            break;
        }
        let per_case = if popularity.is_large(sku) {
            1
        } else {
            case_size(sku).max(1)
        };
        let cases = ((short.max(1.0) / f64::from(per_case)).ceil() as u32).clamp(1, cases_left);
        cases_left -= cases;
        lines.push((sku, cases, per_case));
    }
    lines
}

#[derive(Deserialize)]
struct Placed {
    placed: u32,
    no_space: u32,
}

/// Stock the building straight into bins, each product with a random cover between
/// `reorder_days` and `target_days` of its demand, as in a building mid-cycle.
pub async fn restock(
    api: &Api,
    stow: &str,
    popularity: &Popularity,
    reorder_days: f64,
    target_days: f64,
) -> Result<(), String> {
    let (mut units, mut skus, mut short) = (0u64, 0usize, 0u64);
    for &(sku, per_day) in popularity.demand() {
        let days = rand::rng().random_range(reorder_days..=target_days);
        let wanted =
            ((per_day * days).ceil() as u32).max(if popularity.is_large(sku) { 2 } else { 6 });
        let mut left = wanted;
        while left > 0 {
            match api
                .post::<Placed>(
                    &format!("{stow}/api/opening-stock"),
                    &json!({ "sku": sku, "quantity": left }),
                )
                .await
            {
                Reply::Ok(p) if p.placed > 0 => {
                    left -= p.placed.min(left);
                    units += u64::from(p.placed);
                }
                Reply::Ok(p) => {
                    short += u64::from(left.max(p.no_space));
                    tracing::warn!(
                        %sku,
                        wanted,
                        missing = left,
                        "No room for all its opening stock"
                    );
                    break;
                }
                other => return Err(describe(&format!("opening stock for {sku}"), other)),
            }
        }
        skus += 1;
    }
    tracing::info!(
        products = skus,
        units,
        no_room_for = short,
        "Building stocked"
    );
    Ok(())
}
