//! Simulates pickers working the floor: each claims a pick list from pick-service, walks it in
//! order (a pause per bin for walking and scanning), and confirms each pick.
//!
//! Environment:
//! - `PICK_API`         pick service base URL (default http://localhost:8097)
//! - `PICKERS`          pickers working in parallel (default 4)
//! - `PICK_SECS`        average time per pick, walking included (default 1.0; ±50% per pick)
//! - `ORDERS_PER_LIST`  orders (totes) per pick list (default 8)
//! - `IDLE_EXIT_SECS`   stop after this long with nothing to pick; 0 = keep waiting (default 60)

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
    let settings = Settings {
        api: std::env::var("PICK_API")
            .unwrap_or_else(|_| "http://localhost:8097".into())
            .trim_end_matches('/')
            .to_string(),
        pick_secs: env_or("PICK_SECS", 1.0_f64).max(0.0),
        orders_per_list: env_or("ORDERS_PER_LIST", 8),
        idle_exit: (idle_exit > 0).then(|| Duration::from_secs(idle_exit)),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    tracing::info!(pickers, api = settings.api, "Pickers starting");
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
    let (mut lists, mut units) = (0_u64, 0_u64);
    while let Some(done) = shift.join_next().await {
        let (l, u) = done?;
        lists += l;
        units += u;
    }
    tracing::info!(lists, units, "Shift over");
    Ok(())
}

/// One picker's shift. Returns (lists completed, units picked).
async fn picker(
    picker_id: String,
    http: reqwest::Client,
    settings: Settings,
    shutdown: CancellationToken,
) -> (u64, u64) {
    let (mut lists, mut units) = (0_u64, 0_u64);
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
            let walk = {
                let mut rng = rand::rng();
                settings.pick_secs * rng.random_range(0.5..1.5)
            };
            if pause(Duration::from_secs_f64(walk), &shutdown).await {
                finished = false;
                break;
            }
            match confirm(&http, &settings.api, &list.pick_list_id, task, &shutdown).await {
                Some(result) => {
                    units += u64::from(task.quantity);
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
    (lists, units)
}

/// Confirm one pick, retrying transient failures. `None` means give up on this list (the next
/// claim resumes it).
async fn confirm(
    http: &reqwest::Client,
    api: &str,
    pick_list_id: &str,
    task: &Task,
    shutdown: &CancellationToken,
) -> Option<PickResult> {
    let url = format!("{api}/api/pick-lists/{pick_list_id}/picks");
    for attempt in 1..=5_u32 {
        match http
            .post(&url)
            .json(&json!({ "task_id": task.task_id, "quantity": task.quantity }))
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

/// Sleep, unless shutdown comes first (returns true if it did).
async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        _ = shutdown.cancelled() => true,
    }
}
