use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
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
            .merge(routes)
            .layer(middleware::from_fn(refuse_cross_site));

        let address = bind_address();
        let listener = tokio::net::TcpListener::bind((address.as_str(), port))
            .await
            .map_err(|e| format!("health server could not bind {address}:{port}: {e}"))?;
        tracing::info!(address, port, "HTTP on port {port} (/healthz, /readyz)");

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
/// The address HTTP listens on: `BIND_ADDRESS`, default `127.0.0.1` so a laptop's services
/// aren't open to its network. The container image sets `0.0.0.0`.
pub fn bind_address() -> String {
    std::env::var("BIND_ADDRESS").unwrap_or_else(|_| "127.0.0.1".into())
}

/// Refuse requests that change something when a browser says they come from another site, so
/// a page elsewhere can't make the visitor's browser act on the warehouse (cross-site request
/// forgery). Requests without browser headers (curl, the simulation, other services) are
/// unaffected, as are reads.
async fn refuse_cross_site(request: Request, next: Next) -> Response {
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) && is_cross_site(request.headers())
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "cross-site requests can't change anything" })),
        )
            .into_response();
    }
    next.run(request).await
}

/// From the browser's `Sec-Fetch-Site` if it sent one, else from `Origin` against `Host`
/// (ports aside, so the dashboard's dev server on another port still works).
fn is_cross_site(headers: &HeaderMap) -> bool {
    let value = |name| {
        headers
            .get(name)
            .and_then(|v: &header::HeaderValue| v.to_str().ok())
    };
    if let Some(site) = value(header::HeaderName::from_static("sec-fetch-site")) {
        return site == "cross-site";
    }
    let Some(origin) = value(header::ORIGIN) else {
        return false;
    };
    let host_of = |authority: &str| -> String {
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or(v6),
            None => authority.split(':').next().unwrap_or(authority),
        };
        host.to_ascii_lowercase()
    };
    let Some(origin_host) = origin.split_once("://").map(|(_, rest)| host_of(rest)) else {
        return true; // "null" (a sandboxed page or a file) or garbage
    };
    value(header::HOST).map(host_of) != Some(origin_host)
}

pub fn port_from_env(default: u16) -> u16 {
    std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod cross_site_tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn browsers_on_other_sites_are_refused() {
        assert!(is_cross_site(&headers(&[("sec-fetch-site", "cross-site")])));
        assert!(is_cross_site(&headers(&[
            ("origin", "https://evil.example"),
            ("host", "localhost:8090"),
        ])));
        assert!(is_cross_site(&headers(&[
            ("origin", "null"),
            ("host", "localhost:8090"),
        ])));
    }

    #[test]
    fn the_dashboard_and_non_browsers_are_not() {
        // No browser headers: curl, the simulation, service to service.
        assert!(!is_cross_site(&headers(&[])));
        assert!(!is_cross_site(&headers(&[(
            "sec-fetch-site",
            "same-origin"
        )])));
        // The Vite dev server on another port of the same host.
        assert!(!is_cross_site(&headers(&[("sec-fetch-site", "same-site")])));
        assert!(!is_cross_site(&headers(&[
            ("origin", "http://localhost:5173"),
            ("host", "localhost:8090"),
        ])));
        assert!(!is_cross_site(&headers(&[
            ("origin", "http://[::1]:8090"),
            ("host", "[::1]:8090"),
        ])));
    }
}
