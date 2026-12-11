//! Problem Solve: someone on every shift works through the open cases, oldest first. Stock
//! that wouldn't fit goes back to stow once; if it comes back again it's returned to the
//! supplier. Damaged stock goes back to the supplier, or is liquidated, donated or disposed of.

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
    sku: u64,
    quantity: u32,
}

/// What to do with damaged stock, and how often.
const DAMAGED: [(&str, f64); 4] = [
    ("return_to_vendor", 0.45),
    ("liquidate", 0.25),
    ("donate", 0.10),
    ("dispose", 0.20),
];

pub async fn solver(ctx: Ctx, n: u32) {
    let me = Role::ProblemSolver.worker_id(n);
    let api = &ctx.config.apis.problem_solve;
    // Products this person has already sent back to stow for want of space.
    let mut restowed: HashMap<u64, u32> = HashMap::new();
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
        } else if restowed.get(&case.sku).copied().unwrap_or(0) == 0 {
            ("restow", "Found room; back to stow")
        } else {
            (
                "return_to_vendor",
                "Still no room after a restow; back to the supplier",
            )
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
                    *restowed.entry(case.sku).or_default() += 1;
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
