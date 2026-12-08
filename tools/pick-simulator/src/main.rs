//! Simulates pickers working the floor: each claims a pick list from pick-service, walks it in
//! order (a pause per bin for walking and scanning), and confirms each pick. Now and then a bin
//! holds fewer units than the books say and the picker reports a short pick.
//!
//! ICQA counters work alongside them, counting the bins those shorts flag. The simulation has
//! no real shelves, so a counter "finds" what inventory's books say less the units reported
//! missing: the missing units are taken to be lost.
//!
//! Environment:
//! - `PICK_API`         pick service base URL (default http://localhost:8097)
//! - `PICKERS`          pickers working in parallel (default 4)
//! - `PICK_SECS`        average time per pick, walking included (default 1.0; ±50% per pick)
//! - `ORDERS_PER_LIST`  orders (totes) per pick list (default 8)
//! - `IDLE_EXIT_SECS`   stop after this long with nothing to pick; 0 = keep waiting (default 60)
//! - `SHORT_RATE`       share of picks that come up short (default 0.03)
//! - `COUNTERS`         ICQA counters (default 1; 0 = none). They go home after the pickers.
//! - `COUNT_SECS`       average time per count (default 3.0; ±50%)
//! - `ICQA_API`         icqa service base URL (default http://localhost:8098)
//! - `INVENTORY_API`    inventory service base URL (default http://localhost:8094)

use std::time::{Duration, Instant};

use rand::RngExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct PickList {
    pick_list_id: String,
    tasks: Vec<Task>,
}

#[derive(Deserialize)]
struct Task {
    task_id: String,
    bin_id: String,
    quantity: u32,
    status: String,
}

#[derive(Deserialize)]
struct PickResult {
    order_complete: bool,
}

#[derive(Clone)]
struct Settings {
    api: String,
    pick_secs: f64,
    orders_per_list: u32,
    idle_exit: Option<Duration>,
    short_rate: f64,
    count_secs: f64,
    icqa_api: String,
    inventory_api: String,
}

fn base_url(name: &str, default: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| default.into())
        .trim_end_matches('/')
        .to_string()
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
    let pickers: u32 = env_or("PICKERS", 4_u32).max(1);
    let idle_exit: u64 = env_or("IDLE_EXIT_SECS", 60);
    let counters: u32 = env_or("COUNTERS", 1_u32);
    let settings = Settings {
        api: base_url("PICK_API", "http://localhost:8097"),
        pick_secs: env_or("PICK_SECS", 1.0_f64).max(0.0),
        orders_per_list: env_or("ORDERS_PER_LIST", 8),
        idle_exit: (idle_exit > 0).then(|| Duration::from_secs(idle_exit)),
        short_rate: env_or("SHORT_RATE", 0.03_f64).clamp(0.0, 1.0),
        count_secs: env_or("COUNT_SECS", 3.0_f64).max(0.0),
        icqa_api: base_url("ICQA_API", "http://localhost:8098"),
        inventory_api: base_url("INVENTORY_API", "http://localhost:8094"),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    tracing::info!(pickers, counters, api = settings.api, "Shift starting");
    // Counters keep going until the pickers have gone home and nothing is left to count.
    let pickers_done = CancellationToken::new();
    let mut counting = tokio::task::JoinSet::new();
    for n in 1..=counters {
        counting.spawn(counter(
            format!("CT-{n:02}"),
            http.clone(),
            settings.clone(),
            pickers_done.clone(),
            shutdown.clone(),
        ));
    }
    let mut shift = tokio::task::JoinSet::new();
    for n in 1..=pickers {
        let picker_id = format!("PK-{n:02}");
        shift.spawn(picker(
            picker_id,
            http.clone(),
            settings.clone(),
            shutdown.clone(),
        ));
    }
    let (mut lists, mut units, mut shorts) = (0_u64, 0_u64, 0_u64);
    while let Some(done) = shift.join_next().await {
        let (l, u, s) = done?;
        lists += l;
        units += u;
        shorts += s;
    }
    pickers_done.cancel();
    let mut counts = 0_u64;
    while let Some(done) = counting.join_next().await {
        counts += done?;
    }
    tracing::info!(lists, units, shorts, counts, "Shift over");
    Ok(())
}

/// One picker's shift. Returns (lists completed, units picked, short picks).
async fn picker(
    picker_id: String,
    http: reqwest::Client,
    settings: Settings,
    shutdown: CancellationToken,
) -> (u64, u64, u64) {
    let (mut lists, mut units, mut shorts) = (0_u64, 0_u64, 0_u64);
    let mut idle_since = Instant::now();
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let claim = http
            .post(format!("{}/api/pick-lists", settings.api))
            .json(&json!({ "picker_id": picker_id, "max_orders": settings.orders_per_list }))
            .send()
            .await;
        let list: PickList = match claim {
            Ok(r) if r.status() == StatusCode::NO_CONTENT => {
                if settings
                    .idle_exit
                    .is_some_and(|limit| idle_since.elapsed() >= limit)
                {
                    tracing::info!(picker_id, "Nothing left to pick, going home");
                    break;
                }
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(list) => list,
                Err(e) => {
                    tracing::warn!(picker_id, "Unreadable pick list: {e}");
                    continue;
                }
            },
            Ok(r) => {
                tracing::warn!(picker_id, status = %r.status(), "Couldn't get a pick list");
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
            Err(e) => {
                tracing::warn!(picker_id, "Couldn't reach pick-service: {e}");
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
        };

        tracing::info!(
            picker_id,
            pick_list_id = list.pick_list_id,
            tasks = list.tasks.len(),
            "Walking pick list"
        );
        let mut finished = true;
        for task in list.tasks.iter().filter(|t| t.status == "assigned") {
            let (walk, found) = {
                let mut rng = rand::rng();
                let found = if rng.random_bool(settings.short_rate) {
                    rng.random_range(0..task.quantity)
                } else {
                    task.quantity
                };
                (settings.pick_secs * rng.random_range(0.5..1.5), found)
            };
            if pause(Duration::from_secs_f64(walk), &shutdown).await {
                finished = false;
                break;
            }
            match confirm(
                &http,
                &settings.api,
                &list.pick_list_id,
                task,
                found,
                &shutdown,
            )
            .await
            {
                Some(result) => {
                    units += u64::from(found);
                    if found < task.quantity {
                        shorts += 1;
                        tracing::info!(
                            picker_id,
                            bin_id = task.bin_id,
                            expected = task.quantity,
                            found,
                            "Short pick"
                        );
                    }
                    if result.order_complete {
                        tracing::debug!(picker_id, "Tote complete");
                    }
                }
                None => {
                    finished = false;
                    break;
                }
            }
        }
        if finished {
            lists += 1;
            tracing::info!(
                picker_id,
                pick_list_id = list.pick_list_id,
                "Pick list done"
            );
        }
        idle_since = Instant::now();
    }
    (lists, units, shorts)
}

/// Confirm one pick, retrying transient failures. `None` means give up on this list (the next
/// claim resumes it).
async fn confirm(
    http: &reqwest::Client,
    api: &str,
    pick_list_id: &str,
    task: &Task,
    found: u32,
    shutdown: &CancellationToken,
) -> Option<PickResult> {
    let url = format!("{api}/api/pick-lists/{pick_list_id}/picks");
    for attempt in 1..=5_u32 {
        match http
            .post(&url)
            .json(&json!({ "task_id": task.task_id, "quantity": found }))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => return r.json().await.ok(),
            // Someone (or an earlier attempt) already confirmed it.
            Ok(r) if r.status() == StatusCode::CONFLICT => {
                return Some(PickResult {
                    order_complete: false,
                })
            }
            Ok(r) if r.status().is_client_error() => {
                let status = r.status();
                tracing::warn!(bin_id = task.bin_id, %status, "Pick rejected: {}", r.text().await.unwrap_or_default());
                return None;
            }
            Ok(r) => tracing::warn!(attempt, status = %r.status(), "Retrying pick"),
            Err(e) => tracing::warn!(attempt, "Retrying pick: {e}"),
        }
        if pause(Duration::from_millis(200 * 2_u64.pow(attempt)), shutdown).await {
            return None;
        }
    }
    None
}

#[derive(Deserialize)]
struct Count {
    count_id: String,
    sku: u64,
    bin_id: String,
    units_short: i64,
}

#[derive(Deserialize)]
struct BinStock {
    sku: u64,
    on_hand: i64,
}

/// One ICQA counter's shift. Returns counts submitted.
async fn counter(
    counter_id: String,
    http: reqwest::Client,
    settings: Settings,
    pickers_done: CancellationToken,
    shutdown: CancellationToken,
) -> u64 {
    let mut counts = 0;
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let claim = http
            .post(format!("{}/api/counts/claim", settings.icqa_api))
            .json(&json!({ "counter_id": counter_id }))
            .send()
            .await;
        let count: Count = match claim {
            Ok(r) if r.status() == StatusCode::NO_CONTENT => {
                if pickers_done.is_cancelled() {
                    tracing::info!(counter_id, "Nothing left to count, going home");
                    break;
                }
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(count) => count,
                Err(e) => {
                    tracing::warn!(counter_id, "Unreadable count: {e}");
                    continue;
                }
            },
            other => {
                match other {
                    Ok(r) => {
                        tracing::warn!(counter_id, status = %r.status(), "Couldn't get a count")
                    }
                    Err(e) => tracing::warn!(counter_id, "Couldn't reach icqa-service: {e}"),
                }
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
        };

        let walk = settings.count_secs * rand::rng().random_range(0.5..1.5);
        if pause(Duration::from_secs_f64(walk), &shutdown).await {
            break;
        }
        // What's "really" on the shelf: the books, less what pickers reported missing.
        let books = match http
            .get(format!(
                "{}/api/bins/{}/stock",
                settings.inventory_api, count.bin_id
            ))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r
                .json::<Vec<BinStock>>()
                .await
                .ok()
                .and_then(|rows| rows.into_iter().find(|b| b.sku == count.sku))
                .map_or(0, |b| b.on_hand),
            _ => {
                tracing::warn!(counter_id, "Couldn't read the books; trying again");
                continue;
            }
        };
        let counted = (books - count.units_short).max(0);
        match http
            .post(format!(
                "{}/api/counts/{}/submit",
                settings.icqa_api, count.count_id
            ))
            .json(&json!({ "counter_id": counter_id, "counted": counted }))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() || r.status() == StatusCode::CONFLICT => {
                counts += 1;
                tracing::info!(
                    counter_id,
                    bin_id = count.bin_id,
                    sku = count.sku,
                    counted,
                    "Counted"
                );
            }
            Ok(r) => tracing::warn!(counter_id, status = %r.status(), "Count rejected"),
            Err(e) => tracing::warn!(counter_id, "Couldn't submit count: {e}"),
        }
    }
    counts
}

/// Sleep, unless shutdown comes first (returns true if it did).
async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        _ = shutdown.cancelled() => true,
    }
}
