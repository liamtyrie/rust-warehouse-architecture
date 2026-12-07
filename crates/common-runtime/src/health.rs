use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::BoxError;

/// Liveness and readiness for one process.
///
/// - **`/healthz`** (liveness) answers 200 whenever the process can serve HTTP at all. It
///   deliberately ignores dependencies: if MongoDB is down, restarting every pod won't fix it and
///   only adds churn.
/// - **`/readyz`** (readiness) answers 200 only once start-up has finished, every registered
///   dependency check is passing and recent, and shutdown hasn't begun. Otherwise 503 with a JSON
///   breakdown, which is also handy when debugging by hand.
#[derive(Clone)]
pub struct Health {
    inner: Arc<Inner>,
}

struct Inner {
    service: &'static str,
    started: AtomicBool,
    stopping: AtomicBool,
    checks: RwLock<BTreeMap<&'static str, CheckState>>,
}

#[derive(Clone)]
struct CheckState {
    ok: bool,
    detail: String,
    checked_at: Option<Instant>,
    /// A result older than this counts as failing (the checker itself may be stuck).
    stale_after: Duration,
}

impl Health {
    pub fn new(service: &'static str) -> Self {
        Self {
            inner: Arc::new(Inner {
                service,
                started: AtomicBool::new(false),
                stopping: AtomicBool::new(false),
                checks: RwLock::new(BTreeMap::new()),
            }),
        }
    }

    /// Call once start-up work is done and the service is processing.
    pub fn mark_started(&self) {
        self.inner.started.store(true, Ordering::SeqCst);
    }

    /// Run `check` now and then every `interval` until `token` is cancelled.
    pub fn watch<F, Fut>(
        &self,
        name: &'static str,
        interval: Duration,
        token: &CancellationToken,
        check: F,
    ) where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send,
    {
        self.inner.checks.write().unwrap().insert(
            name,
            CheckState {
                ok: false,
                detail: "not checked yet".into(),
                checked_at: None,
                stale_after: interval * 3,
            },
        );

        let health = self.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                // Bound each check, so a hung dependency (e.g. a driver waiting 30 s to select
                // a server) reports a clear timeout rather than just going stale.
                let result = tokio::select! {
                    _ = token.cancelled() => break,
                    result = tokio::time::timeout(interval, check()) => result
                        .unwrap_or_else(|_| Err(format!("no response within {interval:?}"))),
                };
                health.record(name, result);
            }
        });
    }

    fn record(&self, name: &'static str, result: Result<(), String>) {
        let mut checks = self.inner.checks.write().unwrap();
        let Some(state) = checks.get_mut(name) else {
            return;
        };
        let ok = result.is_ok();
        if ok != state.ok {
            match &result {
                Ok(()) => tracing::info!(check = name, "Dependency check passing"),
                Err(e) if state.checked_at.is_some() => {
                    tracing::warn!(check = name, "Dependency check failing: {e}")
                }
                Err(_) => {}
            }
        }
        state.ok = ok;
        state.detail = result.err().unwrap_or_else(|| "ok".into());
        state.checked_at = Some(Instant::now());
    }

    fn readiness(&self) -> (bool, Value) {
        let started = self.inner.started.load(Ordering::SeqCst);
        let stopping = self.inner.stopping.load(Ordering::SeqCst);
        let checks = self.inner.checks.read().unwrap();

        let mut all_ok = started && !stopping;
        let mut detail = serde_json::Map::new();
        for (name, state) in checks.iter() {
            let age = state.checked_at.map(|t| t.elapsed());
            let fresh = age.is_some_and(|a| a <= state.stale_after);
            let ok = state.ok && fresh;
            all_ok &= ok;
            detail.insert(
                name.to_string(),
                json!({
                    "ok": ok,
                    "detail": if state.ok && !fresh { "stale" } else { state.detail.as_str() },
                    "age_ms": age.map(|a| a.as_millis() as u64),
                }),
            );
        }

        let status = match (started, stopping) {
            (_, true) => "stopping",
            (false, _) => "starting",
            _ if all_ok => "ready",
            _ => "not ready",
        };
        (
            all_ok,
            json!({ "service": self.inner.service, "status": status, "checks": detail }),
        )
    }

    /// Serve `/healthz` and `/readyz` on `port` until `token` is cancelled. Readiness turns
    /// false the moment shutdown starts.
    pub async fn serve(self, port: u16, token: CancellationToken) -> Result<(), BoxError> {
        self.serve_with(Router::new(), port, token).await
    }

    /// Like [`serve`](Self::serve), plus the service's own routes (e.g. a read-only `/api`) on
    /// the same port, so each service exposes one HTTP port.
    pub async fn serve_with(
        self,
        routes: Router,
        port: u16,
        token: CancellationToken,
    ) -> Result<(), BoxError> {
        let app = Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .route("/readyz", get(readyz))
            .with_state(self.clone())
            .merge(routes);

        let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
            .await
            .map_err(|e| format!("health server could not bind port {port}: {e}"))?;
        tracing::info!(port, "HTTP on port {port} (/healthz, /readyz)");

        let inner = self.inner.clone();
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                token.cancelled().await;
                inner.stopping.store(true, Ordering::SeqCst);
            })
            .await?;
        Ok(())
    }
}

async fn readyz(State(health): State<Health>) -> (StatusCode, Json<Value>) {
    let (ready, body) = health.readiness();
    let code = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(body))
}

/// `HEALTH_PORT`, or the service's local default. In Kubernetes every service uses the same
/// port (set via the environment); locally each has its own default so they can run side by side.
pub fn port_from_env(default: u16) -> u16 {
    std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(default)
}
