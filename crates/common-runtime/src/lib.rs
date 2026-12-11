//! Process plumbing shared by every service, so each behaves the same way under an orchestrator
//! such as Kubernetes:
//!
//! - [`logging`]: human-readable logs locally, one-JSON-object-per-line with `LOG_FORMAT=json`.
//! - [`shutdown`]: SIGTERM/SIGINT trigger a graceful stop; components run under a supervisor
//!   that stops the whole process if any one of them fails.
//! - [`health`]: `/healthz` (liveness) and `/readyz` (readiness) over HTTP, fed by periodic
//!   dependency checks ([`checks`]).
//! - [`api`]: small helpers for each service's read-only `/api` routes.
//! - [`site_time`]: the building's local time (UK), for things that happen at set times of day.

pub mod api;
pub mod checks;
pub mod health;
pub mod logging;
pub mod shutdown;
pub mod site_time;

pub use health::Health;
pub use logging::init_logging;
pub use shutdown::{run_components, shutdown_token, BoxError, Component};
pub use tokio_util::sync::CancellationToken;
