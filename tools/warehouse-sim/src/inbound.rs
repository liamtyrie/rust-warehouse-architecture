//! Inbound: trucks arriving, unloaders, and receivers.

use common_events::Sku;
use std::sync::Arc;

use rand::RngExt;
use serde::Deserialize;
use serde_json::json;

use crate::outbound::Popularity;
use crate::sim::{between, setback, vary, Ctx, Reply, Role, Stats};
use crate::supply;

/// Time until the next arrival of something that happens `per_hour` times an hour on average
/// (a Poisson process), or `None` if it doesn't happen this hour.
pub fn next_arrival(per_hour: f64) -> Option<f64> {
    if per_hour <= 0.0 {
        return None;
    }
    let u: f64 = rand::rng().random_range(f64::EPSILON..1.0);
    Some(-u.ln() * 3600.0 / per_hour)
}

/// Wait for the next arrival on an hour-of-day curve. Returns false if stopping.
pub async fn until_next(ctx: &Ctx, curve: &[f64]) -> bool {
    loop {
        let to_hour_end = ctx.clock.until_next_hour();
        match next_arrival(curve[ctx.clock.hour()]) {
            // Arrivals are memoryless, so at the hour boundary we can simply draw again at
            // the new hour's rate.
            Some(gap) if gap < to_hour_end => return ctx.clock.wait(gap).await,
            _ => {
                if !ctx.clock.wait(to_hour_end + 1.0).await {
                    return false;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Truck {
    truck_id: String,
    door: Option<String>,
    cases: u32,
}

/// Suppliers' trucks, arriving through the day with what's running low.
///
/// At each arrival the products most in need of stock (shelf stock less reservations and
/// backorders, plus what's already on its way) are ordered up to `inbound.target_days` of
/// demand, in whole cases: each ordinary product has its own case size, and large items
/// (appliances, furniture) come one per carton. No truck comes if nothing needs ordering.
pub async fn trucks(ctx: Ctx, popularity: Arc<Popularity>) {
    let inbound = &ctx.config.inbound;
    let [lo, hi] = inbound.units_per_case;
    let case_size = |sku: Sku| lo + (stable_hash(sku) % u64::from(hi - lo + 1)) as u32;
    while until_next(&ctx, &inbound.trucks_per_hour).await {
        let available = match supply::available(&ctx.api, &ctx.config.apis.inventory).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!("Supplier couldn't see the stock levels: {e}");
                continue;
            }
        };
        let apis = &ctx.config.apis;
        let on_the_way = match supply::on_the_way(&ctx.api, &apis.inbound, &apis.stow).await {
            Ok(units) => units,
            Err(e) => {
                tracing::warn!("Supplier couldn't see what's already on its way: {e}");
                continue;
            }
        };
        let lines = supply::order(
            &popularity,
            &available,
            &on_the_way,
            inbound.reorder_days,
            inbound.target_days,
            between(inbound.skus_per_truck) as usize,
            inbound.max_cases_per_truck,
            case_size,
        );
        if lines.is_empty() {
            continue;
        }
        let shipment_id = rand::rng().random_range(1_000_000..10_000_000_u64);
        let cases: Vec<_> = lines
            .iter()
            .flat_map(|&(sku, cases, per_case)| {
                (0..cases).map(move |_| json!({ "sku": sku, "quantity": per_case }))
            })
            .collect();
        let body = json!({
            "truck_id": format!("TRK-{}", &uuid::Uuid::new_v4().simple().to_string()[..8].to_uppercase()),
            "shipment_id": shipment_id,
            "cases": cases,
        });
        // The truck id is fixed, so retrying can't bring the same truck twice.
        for _ in 0..5 {
            match ctx
                .api
                .post::<Truck>(&format!("{}/api/trucks", ctx.config.apis.inbound), &body)
                .await
            {
                Reply::Ok(truck) => {
                    Stats::add(&ctx.stats.trucks, 1);
                    tracing::info!(
                        time = ctx.clock.label(),
                        truck_id = truck.truck_id,
                        cases = truck.cases,
                        door = truck.door.as_deref().unwrap_or("yard"),
                        "Truck arrived"
                    );
                    break;
                }
                other => {
                    if !setback(&ctx, "truck", "Couldn't check the truck in", other).await {
                        return;
                    }
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Case {
    case_id: String,
    sku: Sku,
    quantity: u32,
}

/// Pulls cases off the trucks at the doors onto the dock.
pub async fn unloader(ctx: Ctx, n: u32) {
    let me = Role::Unloader.worker_id(n);
    while ctx.clock_in(Role::Unloader, n).await {
        let trucks = match ctx
            .api
            .get::<Vec<Truck>>(&format!(
                "{}/api/trucks?status=unloading",
                ctx.config.apis.inbound
            ))
            .await
        {
            Reply::Ok(trucks) if !trucks.is_empty() => trucks,
            Reply::Ok(_) | Reply::Nothing => {
                if !ctx.clock.idle().await {
                    return;
                }
                continue;
            }
            other => {
                if !setback(&ctx, &me, "Couldn't see the doors", other).await {
                    return;
                }
                continue;
            }
        };
        // Unloaders spread themselves across the trucks at the doors.
        let truck = &trucks[(n as usize - 1) % trucks.len()];
        if !ctx.clock.wait(vary(ctx.config.work.unload_case)).await {
            return;
        }
        match ctx
            .api
            .post::<Case>(
                &format!(
                    "{}/api/trucks/{}/unload",
                    ctx.config.apis.inbound, truck.truck_id
                ),
                &json!({ "associate_id": me }),
            )
            .await
        {
            Reply::Ok(_) => Stats::add(&ctx.stats.cases_unloaded, 1),
            // Someone else took the last case, or the truck left meanwhile.
            Reply::Nothing | Reply::Refused(reqwest::StatusCode::CONFLICT, _) => {}
            other => {
                if !setback(&ctx, &me, "Couldn't unload", other).await {
                    return;
                }
            }
        }
    }
}

/// Opens cases from the dock and scans their units into totes for stow.
pub async fn receiver(ctx: Ctx, n: u32) {
    let me = Role::Receiver.worker_id(n);
    let badge: u64 = me.parse().unwrap_or(2000);
    let api = &ctx.config.apis.inbound;
    while ctx.clock_in(Role::Receiver, n).await {
        let case: Case = match ctx
            .api
            .post(
                &format!("{api}/api/cases/claim"),
                &json!({ "receiver_id": badge }),
            )
            .await
        {
            Reply::Ok(case) => case,
            Reply::Nothing => {
                if !ctx.clock.idle().await {
                    return;
                }
                continue;
            }
            other => {
                if !setback(&ctx, &me, "Couldn't get a case", other).await {
                    return;
                }
                continue;
            }
        };
        let work = &ctx.config.work;
        let took = vary(work.receive_case + work.receive_unit * f64::from(case.quantity));
        if !ctx.clock.wait(took).await {
            return;
        }
        let (damaged, tote_id) = {
            let mut rng = rand::rng();
            let damaged = (0..case.quantity)
                .filter(|_| rng.random_bool(work.damage_rate))
                .count() as u32;
            let tote = format!("TOTE-{:08X}", rng.random::<u32>());
            (damaged, tote)
        };
        match ctx
            .api
            .post::<serde_json::Value>(
                &format!("{api}/api/cases/{}/receive", case.case_id),
                &json!({ "receiver_id": badge, "tote_id": tote_id, "damaged": damaged }),
            )
            .await
        {
            Reply::Ok(_) => {
                Stats::add(&ctx.stats.cases_received, 1);
                Stats::add(&ctx.stats.units_received, u64::from(case.quantity));
                Stats::add(&ctx.stats.units_damaged, u64::from(damaged));
                tracing::debug!(
                    receiver = me,
                    case_id = case.case_id,
                    sku = %case.sku,
                    tote_id,
                    "Received"
                );
            }
            Reply::Refused(reqwest::StatusCode::CONFLICT, message) => {
                tracing::info!(
                    receiver = me,
                    case_id = case.case_id,
                    "Case not received: {message}"
                )
            }
            other => {
                if !setback(&ctx, &me, "Couldn't receive", other).await {
                    return;
                }
            }
        }
    }
}

/// The same number for a product on every run (unlike `std`'s randomly seeded hasher), so
/// each product keeps its case size.
fn stable_hash(sku: Sku) -> u64 {
    sku.as_str().bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}
