//! Stowers: take a tote from receive and empty it into the bins stow suggests.

use serde::Deserialize;
use serde_json::json;

use crate::sim::{setback, vary, Ctx, Reply, Role, Stats};

#[derive(Deserialize)]
struct Suggestion {
    sku: u64,
    bin_id: String,
    quantity: u32,
}

#[derive(Deserialize)]
struct Problem {
    sku: u64,
    quantity: u32,
}

#[derive(Deserialize)]
struct Tote {
    trip_id: String,
    tote_id: String,
    status: String,
    suggestion: Option<Suggestion>,
    #[serde(default)]
    problems: Vec<Problem>,
}

pub async fn stower(ctx: Ctx, n: u32) {
    let me = Role::Stower.worker_id(n);
    let api = &ctx.config.apis.stow;
    while ctx.clock_in(Role::Stower, n).await {
        let mut tote: Tote = match ctx
            .api
            .post(
                &format!("{api}/api/stow-totes/claim"),
                &json!({ "stower_id": me }),
            )
            .await
        {
            Reply::Ok(tote) => tote,
            Reply::Nothing => {
                if !ctx.clock.idle().await {
                    return;
                }
                continue;
            }
            other => {
                if !setback(&ctx, &me, "Couldn't get a tote", other).await {
                    return;
                }
                continue;
            }
        };
        let work = &ctx.config.work;
        // Bin by bin until the tote is empty.
        while tote.status == "stowing" {
            let Some(next) = &tote.suggestion else { break };
            let took = vary(work.stow_walk + work.stow_unit * f64::from(next.quantity));
            if !ctx.clock.wait(took).await {
                return;
            }
            let (sku, quantity) = (next.sku, next.quantity);
            match ctx
                .api
                .post::<Tote>(
                    &format!("{api}/api/stow-totes/{}/stow", tote.trip_id),
                    &json!({ "stower_id": me, "bin_id": next.bin_id, "sku": next.sku }),
                )
                .await
            {
                Reply::Ok(updated) => {
                    Stats::add(&ctx.stats.units_stowed, u64::from(quantity));
                    ctx.pipeline.arrived(sku, quantity);
                    tote = updated;
                }
                // The tote changed under us: claiming again resumes it with a fresh suggestion.
                Reply::Refused(reqwest::StatusCode::CONFLICT, message) => {
                    tracing::info!(
                        stower = me,
                        tote_id = tote.tote_id,
                        "Stow refused: {message}"
                    );
                    break;
                }
                other => {
                    if !setback(&ctx, &me, "Couldn't stow", other).await {
                        return;
                    }
                    break;
                }
            }
        }
        if tote.status == "done" {
            Stats::add(&ctx.stats.totes_stowed, 1);
            for p in &tote.problems {
                ctx.pipeline.arrived(p.sku, p.quantity);
            }
            let to_problem_solve: u32 = tote.problems.iter().map(|p| p.quantity).sum();
            if to_problem_solve > 0 {
                Stats::add(
                    &ctx.stats.units_to_problem_solve,
                    u64::from(to_problem_solve),
                );
                // A walk to the Problem Solve desk with what wouldn't fit.
                if !ctx.clock.wait(vary(work.stow_walk)).await {
                    return;
                }
            }
        }
    }
}
