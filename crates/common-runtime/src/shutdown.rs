use std::future::Future;
use std::pin::Pin;

use futures::future::join_all;
use tokio_util::sync::CancellationToken;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A named, long-running part of a service (a consumer, a relay, the health server...).
pub struct Component<'a> {
    name: &'static str,
    future: Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send + 'a>>,
}

impl<'a> Component<'a> {
    pub fn new<F, E>(name: &'static str, future: F) -> Self
    where
        F: Future<Output = Result<(), E>> + Send + 'a,
        E: Into<BoxError>,
    {
        Self {
            name,
            future: Box::pin(async move { future.await.map_err(Into::into) }),
        }
    }
}

/// A token that is cancelled when the process receives SIGTERM (what Kubernetes sends before
/// stopping a pod) or SIGINT (Ctrl-C).
pub fn shutdown_token() -> CancellationToken {
    let token = CancellationToken::new();
    let trigger = token.clone();
    tokio::spawn(async move {
        let signal = wait_for_signal().await;
        tracing::info!(signal, "Shutdown requested, finishing in-flight work");
        trigger.cancel();
    });
    token
}

#[cfg(unix)]
async fn wait_for_signal() -> &'static str {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => "SIGINT",
        _ = terminate.recv() => "SIGTERM",
    }
}

#[cfg(not(unix))]
async fn wait_for_signal() -> &'static str {
    let _ = tokio::signal::ctrl_c().await;
    "ctrl-c"
}

/// Run components until shutdown.
///
/// Every component is expected to run until `token` is cancelled and then return promptly. If
/// one stops early, with an error or without, that's treated as a failure: the token is
/// cancelled so the others stop too, and the error is returned so the process exits non-zero
/// and the orchestrator restarts it. A half-working process (say, a relay whose consumer has
/// died) is worse than a restart.
pub async fn run_components(
    token: &CancellationToken,
    components: Vec<Component<'_>>,
) -> Result<(), BoxError> {
    let supervised = components.into_iter().map(|component| {
        let token = token.clone();
        async move {
            let result = component.future.await;
            let result = match result {
                Ok(()) if !token.is_cancelled() => {
                    Err(format!("{} stopped unexpectedly", component.name).into())
                }
                other => other,
            };
            if let Err(e) = &result {
                if !token.is_cancelled() {
                    tracing::error!(component = component.name, "Failed, shutting down: {e}");
                }
            }
            token.cancel();
            (component.name, result)
        }
    });

    let mut first_error = None;
    for (name, result) in join_all(supervised).await {
        match result {
            Ok(()) => tracing::debug!(component = name, "Stopped"),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }

    match first_error {
        Some(e) => Err(e),
        None => {
            tracing::info!("Shutdown complete");
            Ok(())
        }
    }
}
