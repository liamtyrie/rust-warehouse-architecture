use tracing_subscriber::EnvFilter;

/// Initialise logging.
///
/// - `RUST_LOG` sets the filter (default `info`).
/// - `LOG_FORMAT=json` writes one JSON object per line, with event fields at the top level, for
///   log collectors in a cluster. Anything else gives readable text for local development.
pub fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let json = std::env::var("LOG_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("json"));

    if json {
        tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_current_span(false)
            .with_span_list(false)
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}
