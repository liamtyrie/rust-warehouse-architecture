//! Problem Solve: someone on every shift works through the open cases, oldest first. Stock
//! that wouldn't fit goes back to stow, unless the same product bounced straight back from a
//! restow in the last couple of hours, when it's returned to the supplier; stock no bin could
//! ever take goes back to the supplier at once. Damaged stock goes back to the supplier, or is
//! liquidated, donated or disposed of.

use common_events::Sku;
use std::collections::HashMap;

use rand::RngExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;

use crate::sim::{setback, vary, Ctx, Reply, Role, Stats};

#[derive(Deserialize)]
struct Case {
    problem_id: String,
    reason: String,
    sku: Sku,
    quantity: u32,
}

/// What to do with damaged stock, and how often.
const DAMAGED: [(&str, f64); 4] = [
    ("return_to_vendor", 0.45),
    ("liquidate", 0.25),
    ("donate", 0.10),
    ("dispose", 0.20),
];

/// A product sent back to stow that's back here within this long still has no room, so it's
/// returned rather than restowed again. Later on, space has had time to free up.
const BOUNCED_WITHIN_SECS: f64 = 2.0 * 3600.0;

pub async fn solver(ctx: Ctx, n: u32) {
    let me = Role::ProblemSolver.worker_id(n);
    let api = &ctx.config.apis.problem_solve;
    // When this person last sent each product back to stow for want of space.
    let mut restowed: HashMap<Sku, f64> = HashMap::new();
    while ctx.clock_in(Role::ProblemSolver, n).await {
        let cases: Vec<Case> = match ctx
            .api
            .get(&format!("{api}/api/cases?status=open&limit=20"))
            .await
        {
            Reply::Ok(cases) => cases,
            other => {
                if !setback(&ctx, &me, "Couldn't see the Problem Solve queue", other).await {
                    return;
                }
                continue;
            }
        };
        if cases.is_empty() {
            if !ctx.clock.idle().await {
                return;
            }
            continue;
        }
        // Colleagues start at different points in the queue rather than all on the oldest.
        let case = &cases[(n as usize - 1) % cases.len()];
        if !ctx.clock.wait(vary(ctx.config.work.problem_case)).await {
            return;
        }
        let (resolution, notes) = if case.reason == "damaged" {
            let mut roll = rand::rng().random_range(0.0..1.0);
            let choice = DAMAGED
                .iter()
                .find(|(_, share)| {
                    roll -= share;
                    roll < 0.0
                })
                .map_or("dispose", |(r, _)| r);
            (choice, "Checked the damage")
        } else if case.reason == "unknown_product" {
            // Stow can't place it until the catalog has it; the supplier takes it back.
            (
                "return_to_vendor",
                "Not in the catalog; back to the supplier",
            )
        } else if case.reason == "no_compatible_location" {
            // No bin in the building could ever take it: restowing won't help.
            (
                "return_to_vendor",
                "Nowhere in the building takes this; back to the supplier",
            )
        } else if restowed
            .get(&case.sku)
            .is_some_and(|at| ctx.clock.now() - at < BOUNCED_WITHIN_SECS)
        {
            (
                "return_to_vendor",
                "Still no room after a restow; back to the supplier",
            )
        } else {
            ("restow", "Found room; back to stow")
        };
        match ctx
            .api
            .post::<serde_json::Value>(
                &format!("{api}/api/cases/{}/resolve", case.problem_id),
                &json!({ "resolution": resolution, "notes": format!("{me}: {notes}") }),
            )
            .await
        {
            Reply::Ok(_) => {
                Stats::add(&ctx.stats.cases_resolved, 1);
                if resolution == "restow" {
                    restowed.insert(case.sku, ctx.clock.now());
                    Stats::add(&ctx.stats.units_restowed, u64::from(case.quantity));
                } else {
                    Stats::add(&ctx.stats.units_written_off, u64::from(case.quantity));
                }
            }
            // Someone else (or a person at the dashboard) got there first.
            Reply::Refused(StatusCode::CONFLICT | StatusCode::NOT_FOUND, _) => {}
            other => {
                if !setback(&ctx, &me, "Couldn't resolve a case", other).await {
                    return;
                }
            }
        }
    }
}
