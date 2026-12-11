//! Backend for the dashboard (`client/`). It holds no data and makes no decisions: reads are
//! combined or passed through, and the few actions (e.g. resolving a Problem Solve case) are
//! forwarded to the service that owns them.
//!
//! - `GET /api/overview`: every service's readiness and outbox backlog, and the event pipeline
//!   from Kafka (topics, consumer-group lag, dead-letter counts), in one call.
//! - `GET`/`POST /api/services/{service}/{path}`: passes through to that service's own
//!   `/api/{path}`. Services own their data; this just gives the browser one address.
//! - Everything else: the built dashboard from `STATIC_DIR`, if set (single origin, no CORS).
//!
//! Environment:
//! - `SERVICES`: `name=url,...` (default: the local ports 8091–8097)
//! - `STATIC_DIR`: built dashboard to serve (e.g. `client/dist`)
//! - `HEALTH_PORT`: HTTP port (default 8090), plus the usual `KAFKA_BROKERS`, `LOG_FORMAT`

mod overview;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use common_kafka::{GroupInspector, KafkaConfig};
use common_runtime::{
    health::port_from_env, run_components, shutdown_token, BoxError, Component, Health,
};
use serde_json::json;
use tower_http::services::{ServeDir, ServeFile};

const HTTP_PORT: u16 = 8090;
const DEFAULT_SERVICES: &str = "catalog-service=http://localhost:8091,\
    inbound-relay=http://localhost:8092,\
    stow-service=http://localhost:8093,\
    inventory-service=http://localhost:8094,\
    problem-solve-service=http://localhost:8095,\
    order-service=http://localhost:8096,\
    pick-service=http://localhost:8097,\
    icqa-service=http://localhost:8098,\
    pack-service=http://localhost:8099,\
    ship-service=http://localhost:8100,\
    delivery-service=http://localhost:8101";

#[derive(Clone)]
pub struct AppState {
    http: reqwest::Client,
    /// (name, base URL), in pipeline order.
    services: Arc<Vec<(String, String)>>,
    inspector: Arc<GroupInspector>,
}

impl AppState {
    fn base_url(&self, service: &str) -> Option<&str> {
        self.services
            .iter()
            .find(|(name, _)| name == service)
            .map(|(_, url)| url.as_str())
    }
}

fn parse_services(spec: &str) -> Result<Vec<(String, String)>, BoxError> {
    spec.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|entry| {
            let (name, url) = entry
                .split_once('=')
                .ok_or_else(|| format!("SERVICES entry {entry:?} should be name=url"))?;
            Ok((
                name.trim().to_string(),
                url.trim().trim_end_matches('/').to_string(),
            ))
        })
        .collect()
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    common_runtime::init_logging();
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), BoxError> {
    let shutdown = shutdown_token();
    let services = parse_services(
        &std::env::var("SERVICES").unwrap_or_else(|_| DEFAULT_SERVICES.to_string()),
    )?;
    let state = AppState {
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?,
        services: Arc::new(services),
        inspector: Arc::new(GroupInspector::new(
            &KafkaConfig::from_env(),
            Duration::from_secs(3),
        )),
    };

    let mut routes = Router::new()
        .route("/api/overview", get(overview::overview))
        .route("/api/services/{service}/{*path}", get(proxy).post(proxy))
        .with_state(state);
    if let Ok(dir) = std::env::var("STATIC_DIR") {
        // Unknown paths get index.html (with a 200) so client-side routes survive a page refresh.
        let index = ServeFile::new(format!("{dir}/index.html"));
        routes = routes.fallback_service(ServeDir::new(&dir).fallback(index));
        tracing::info!(dir, "Serving the dashboard");
    }

    let health = Health::new("warehouse-api");
    health.mark_started();
    run_components(
        &shutdown,
        vec![Component::new(
            "http",
            health.serve_with(routes, port_from_env(HTTP_PORT), shutdown.clone()),
        )],
    )
    .await
}

/// `GET`/`POST /api/services/{service}/{path}` → the same request to `{service}/api/{path}`,
/// response passed through. POSTs must be JSON (`Content-Type: application/json`), which a
/// page on another site can't send without the browser asking first; cross-site requests are
/// refused before they get here (see `common_runtime::health`).
async fn proxy(
    State(state): State<AppState>,
    Path((service, _)): Path<(String, String)>,
    uri: Uri,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let refuse = |status: StatusCode, error: String| {
        (status, Json(json!({ "error": error }))).into_response()
    };
    let Some(base) = state.base_url(&service) else {
        return refuse(StatusCode::NOT_FOUND, format!("unknown service {service}"));
    };
    // The path as sent, still encoded: the router's decoded copy would turn an id containing
    // `/` (encoded as `%2F`) into two segments.
    let raw = uri
        .path()
        .strip_prefix("/api/services/")
        .and_then(|rest| rest.split_once('/'))
        .map_or("", |(_, path)| path);
    let Some(mut url) = upstream_url(base, raw) else {
        return refuse(StatusCode::BAD_REQUEST, format!("bad path {raw:?}"));
    };
    url.set_query(query.as_deref());

    let request = if method == Method::POST {
        let json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
        if !json {
            return refuse(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "POST bodies must be application/json".into(),
            );
        }
        state
            .http
            .post(url.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
    } else {
        state.http.get(url.clone())
    };
    let response = match request.send().await {
        Ok(response) => response,
        Err(e) => {
            tracing::debug!(%url, "Proxy request failed: {e}");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("{service} is unreachable") })),
            )
                .into_response();
        }
    };
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    match response.bytes().await {
        Ok(body) => (
            status,
            [(header::CONTENT_TYPE, "application/json")],
            Body::from(body),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": format!("{service}: {e}") })),
        )
            .into_response(),
    }
}

/// `{base}/api/{path}`, for `path` as the client sent it (percent-encoded). Each segment is
/// decoded and encoded again on its own, so an encoded `/`, `?` or `#` stays inside its segment,
/// and `.` or `..` (however they're encoded) can't take a request outside the service's `/api`.
fn upstream_url(base: &str, path: &str) -> Option<reqwest::Url> {
    let segments: Vec<String> = path.split('/').map(percent_decode).collect::<Option<_>>()?;
    if segments
        .iter()
        .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return None;
    }
    let mut url = reqwest::Url::parse(base).ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push("api")
        .extend(segments);
    Some(url)
}

/// `%XX` escapes decoded; `None` if one is malformed or the result isn't UTF-8.
fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_service_list() {
        let services = parse_services("a=http://x:1/, b = http://y:2 ,").unwrap();
        assert_eq!(
            services,
            vec![
                ("a".to_string(), "http://x:1".to_string()),
                ("b".to_string(), "http://y:2".to_string())
            ]
        );
        assert!(parse_services("nope").is_err());
    }

    #[test]
    fn upstream_paths_stay_under_api() {
        let url = |path| upstream_url("http://x:1", path).map(|u| u.to_string());
        assert_eq!(
            url("cases/c-1/resolve").as_deref(),
            Some("http://x:1/api/cases/c-1/resolve")
        );
        // An id with `/`, `?` or `#` in it stays one segment.
        assert_eq!(
            url("tracking/TBA%2F123").as_deref(),
            Some("http://x:1/api/tracking/TBA%2F123")
        );
        assert_eq!(
            url("cases/a%3Fb%23c").as_deref(),
            Some("http://x:1/api/cases/a%3Fb%23c")
        );
        // No way out of /api, however it's spelled.
        assert_eq!(url("../../healthz"), None);
        assert_eq!(url("%2e%2e/healthz"), None);
        assert_eq!(url("cases/./x"), None);
        assert_eq!(url("cases//x"), None);
        assert_eq!(url("cases/%zz"), None);
    }
}
