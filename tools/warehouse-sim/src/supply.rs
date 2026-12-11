//! Supply: suppliers sending what's selling. Each product's demand (units a day) comes from
//! the order model; a product is reordered when its stock on the shelves plus what's already
//! on its way falls below `inbound.reorder_days` of demand, up to `inbound.target_days`.
//! `warehouse-sim restock` stocks an empty building as if it had been running a while: each
//! product somewhere between its reorder level and its target, so reorders start straight away
//! and keep coming.

use std::collections::HashMap;
use std::sync::Mutex;

use rand::RngExt;
use serde::Deserialize;
use serde_json::json;

use crate::outbound::Popularity;
use crate::sim::{Api, Reply};

/// Units sent by suppliers that haven't reached a bin yet: on trucks, on the dock, in totes.
/// Stowing (or sending to Problem Solve) takes them off; anything not accounted for within a
/// day is forgotten, so damaged or lost units are reordered.
#[derive(Default)]
pub struct Pipeline {
    /// (simulated time sent, sku, units still on their way), oldest first.
    entries: Mutex<Vec<(f64, u64, u32)>>,
}

const PIPELINE_SECS: f64 = 24.0 * 3600.0;

impl Pipeline {
    pub fn add(&self, now: f64, sku: u64, units: u32) {
        self.entries.lock().unwrap().push((now, sku, units));
    }

    /// Units of `sku` that have arrived somewhere (a bin, or Problem Solve).
    pub fn arrived(&self, sku: u64, mut units: u32) {
        let mut entries = self.entries.lock().unwrap();
        for entry in entries.iter_mut().filter(|e| e.1 == sku) {
            let take = units.min(entry.2);
            entry.2 -= take;
            units -= take;
            if units == 0 {
                break;
            }
        }
        entries.retain(|e| e.2 > 0);
    }

    /// Units on their way, per sku.
    pub fn on_the_way(&self, now: f64) -> HashMap<u64, u32> {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|e| now - e.0 < PIPELINE_SECS);
        let mut totals = HashMap::new();
        for (_, sku, units) in entries.iter() {
            *totals.entry(*sku).or_default() += units;
        }
        totals
    }
}

#[derive(Deserialize)]
struct StockRow {
    sku: u64,
    on_hand: i64,
    reserved: i64,
}

#[derive(Deserialize)]
struct Backorder {
    lines: Vec<BackorderLine>,
}

#[derive(Deserialize)]
struct BackorderLine {
    sku: u64,
    quantity: i64,
}

/// Units available to sell, per sku: on the shelves, less what's reserved and what customers
/// are already waiting for.
pub async fn available(api: &Api, inventory: &str) -> Result<HashMap<u64, i64>, String> {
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
    let mut available: HashMap<u64, i64> = rows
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
    available: &HashMap<u64, i64>,
    on_the_way: &HashMap<u64, u32>,
    reorder_days: f64,
    target_days: f64,
    max_products: usize,
    max_cases: u32,
    case_size: impl Fn(u64) -> u32,
) -> Vec<(u64, u32, u32)> {
    // (days of cover, sku, units short of target)
    let mut low: Vec<(f64, u64, f64)> = popularity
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
                        sku,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipeline_counts_what_is_on_its_way() {
        let p = Pipeline::default();
        p.add(0.0, 1, 10);
        p.add(10.0, 1, 5);
        p.add(10.0, 2, 3);
        p.arrived(1, 12);
        assert_eq!(p.on_the_way(20.0), HashMap::from([(1, 3), (2, 3)]));
        // Forgotten after a day.
        assert!(p.on_the_way(PIPELINE_SECS + 11.0).is_empty());
    }
}
