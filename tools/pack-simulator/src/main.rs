//! Simulates packers at pack stations: each claims the next picked order from pack-service,
//! takes a while to scan its totes and pack it (longer for more units), then confirms it,
//! printing the labels. Ship takes it from there.
//!
//! Environment:
//! - `PACK_API`        pack service base URL (default http://localhost:8099)
//! - `PACKERS`         packers working in parallel (default 2)
//! - `PACK_SECS`       average time per order, plus a tenth of that per unit (default 2.0; ±50%)
//! - `IDLE_EXIT_SECS`  stop after this long with nothing to pack; 0 = keep waiting (default 60)

use std::time::{Duration, Instant};

use rand::RngExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct PackJob {
    order_id: String,
    units: u32,
}

#[derive(Deserialize)]
struct Packed {
    packages: Vec<serde_json::Value>,
}

#[derive(Clone)]
struct Settings {
    api: String,
    pack_secs: f64,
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
    let packers: u32 = env_or("PACKERS", 2_u32).max(1);
    let idle_exit: u64 = env_or("IDLE_EXIT_SECS", 60);
    let settings = Settings {
        api: std::env::var("PACK_API")
            .unwrap_or_else(|_| "http://localhost:8099".into())
            .trim_end_matches('/')
            .to_string(),
        pack_secs: env_or("PACK_SECS", 2.0_f64).max(0.0),
        idle_exit: (idle_exit > 0).then(|| Duration::from_secs(idle_exit)),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    tracing::info!(packers, api = settings.api, "Packers starting");
    let mut shift = tokio::task::JoinSet::new();
    for n in 1..=packers {
        shift.spawn(packer(
            format!("PA-{n:02}"),
            http.clone(),
            settings.clone(),
            shutdown.clone(),
        ));
    }
    let (mut orders, mut packages) = (0_u64, 0_u64);
    while let Some(done) = shift.join_next().await {
        let (o, p) = done?;
        orders += o;
        packages += p;
    }
    tracing::info!(orders, packages, "Shift over");
    Ok(())
}

/// One packer's shift. Returns (orders packed, packages labelled).
async fn packer(
    packer_id: String,
    http: reqwest::Client,
    settings: Settings,
    shutdown: CancellationToken,
) -> (u64, u64) {
    let (mut orders, mut packages) = (0_u64, 0_u64);
    let mut idle_since = Instant::now();
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let claim = http
            .post(format!("{}/api/pack-jobs/claim", settings.api))
            .json(&json!({ "packer_id": packer_id }))
            .send()
            .await;
        let job: PackJob = match claim {
            Ok(r) if r.status() == StatusCode::NO_CONTENT => {
                if settings
                    .idle_exit
                    .is_some_and(|limit| idle_since.elapsed() >= limit)
                {
                    tracing::info!(packer_id, "Nothing left to pack, going home");
                    break;
                }
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(job) => job,
                Err(e) => {
                    tracing::warn!(packer_id, "Unreadable pack job: {e}");
                    continue;
                }
            },
            other => {
                match other {
                    Ok(r) => {
                        tracing::warn!(packer_id, status = %r.status(), "Couldn't get an order")
                    }
                    Err(e) => tracing::warn!(packer_id, "Couldn't reach pack-service: {e}"),
                }
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
                continue;
            }
        };

        let work = settings.pack_secs
            * (1.0 + 0.1 * f64::from(job.units))
            * rand::rng().random_range(0.5..1.5);
        if pause(Duration::from_secs_f64(work), &shutdown).await {
            break;
        }
        match http
            .post(format!(
                "{}/api/pack-jobs/{}/pack",
                settings.api, job.order_id
            ))
            .json(&json!({ "packer_id": packer_id }))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let labelled = r.json::<Packed>().await.map_or(0, |p| p.packages.len());
                orders += 1;
                packages += labelled as u64;
                tracing::info!(
                    packer_id,
                    order_id = job.order_id,
                    packages = labelled,
                    "Packed"
                );
            }
            Ok(r) if r.status() == StatusCode::CONFLICT => {}
            Ok(r) => {
                let status = r.status();
                tracing::warn!(
                    packer_id,
                    order_id = job.order_id,
                    %status,
                    "Couldn't pack: {}",
                    r.text().await.unwrap_or_default()
                );
                if pause(Duration::from_secs(3), &shutdown).await {
                    break;
                }
            }
            Err(e) => tracing::warn!(packer_id, "Couldn't reach pack-service: {e}"),
        }
        idle_since = Instant::now();
    }
    (orders, packages)
}

/// Sleep, unless shutdown comes first (returns true if it did).
async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        _ = shutdown.cancelled() => true,
    }
}
