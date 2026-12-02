//! Shared HTTP/TLS serving and graceful shutdown for kopiur's server binaries.
//!
//! The admission webhook and the web UI serve an axum `Router` the same way:
//! plain HTTP by default, HTTPS when a cert/key pair is configured, a serving
//! cert that is hot-reloaded from disk, and a graceful drain on SIGTERM. The
//! controller races its own work against the same [`shutdown_signal`]. This
//! crate is the one home for that plumbing; the callers supply only what really
//! differs between them — the bind-failure remediation text, the reload
//! interval, and the label that names the server in log lines.
//!
//! The rustls crypto provider is NOT installed here: each binary installs ring
//! at the top of `main`, before anything (kube clients included) can build a
//! rustls config, and that ordering must stay the binary's decision.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use tokio::signal;

#[cfg(test)]
mod tests;

/// How long in-flight HTTPS connections get to finish after a shutdown signal
/// before axum-server drops them.
pub const TLS_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The cert/key pair an HTTPS server terminates TLS with, and how often it is
/// re-read from disk.
#[derive(Debug, Clone, Copy)]
pub struct TlsFiles<'a> {
    /// PEM certificate chain.
    pub cert: &'a Path,
    /// PEM private key.
    pub key: &'a Path,
    /// Interval between re-reads of `cert`/`key` into the live config.
    pub reload_every: Duration,
}

/// Serve `router` on `addr` over plain HTTP until SIGTERM or Ctrl-C.
///
/// `bind_error` is the full context attached when the listener cannot bind — it
/// should name the address and the setting that fixes it (typically the IPv4
/// fallback for a cluster with IPv6 disabled), because that is the only thing
/// the operator will see in the pod's logs.
pub async fn serve_http(
    addr: SocketAddr,
    router: axum::Router,
    bind_error: &str,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| bind_error.to_string())?;
    tracing::info!(%addr, "listening (http)");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Serve `router` on `addr` over HTTPS until SIGTERM or Ctrl-C, terminating TLS
/// with `tls.cert`/`tls.key`.
///
/// The serving cert is re-read every `tls.reload_every` (see
/// [`spawn_cert_reload`]), so a rotated leaf — the controller rewriting the
/// webhook's Secret, or cert-manager rewriting the UI's, with the kubelet syncing
/// it into the mounted files — is served without a pod restart. On a shutdown
/// signal in-flight connections get [`TLS_DRAIN_TIMEOUT`] to finish.
///
/// `bind_error` is attached when the listener cannot bind (see [`serve_http`]);
/// `label` names this server (e.g. `webhook`, `kopiur-ui`) in the cert-load
/// error and the reload log lines.
pub async fn serve_tls(
    addr: SocketAddr,
    router: axum::Router,
    tls: TlsFiles<'_>,
    bind_error: &str,
    label: &str,
) -> anyhow::Result<()> {
    let config = RustlsConfig::from_pem_file(tls.cert, tls.key)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "failed to load the {label} TLS cert/key from {} and {}: {e}",
                tls.cert.display(),
                tls.key.display()
            )
        })?;

    // A reload failure (mid-write files, most often) keeps the current config
    // and is retried next tick — it is never fatal.
    spawn_cert_reload(
        config.clone(),
        tls.cert.to_path_buf(),
        tls.key.to_path_buf(),
        tls.reload_every,
        label.to_string(),
    );

    let handle = Handle::new();
    // Trigger graceful shutdown of axum-server when a signal arrives.
    let shutdown_handle = handle.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("shutdown signal received; draining connections");
        shutdown_handle.graceful_shutdown(Some(TLS_DRAIN_TIMEOUT));
    });

    tracing::info!(%addr, "listening (https)");
    axum_server::bind_rustls(addr, config)
        .handle(handle)
        .serve(router.into_make_service())
        .await
        .with_context(|| bind_error.to_string())?;
    Ok(())
}

/// Periodically re-read the cert/key PEM files into the live [`RustlsConfig`],
/// so a rotated serving leaf is picked up with zero downtime. The first tick
/// fires immediately and is skipped (the config was just loaded).
fn spawn_cert_reload(
    config: RustlsConfig,
    cert_path: PathBuf,
    key_path: PathBuf,
    every: Duration,
    label: String,
) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        ticker.tick().await; // consume the immediate first tick
        loop {
            ticker.tick().await;
            match config.reload_from_pem_file(&cert_path, &key_path).await {
                Ok(()) => tracing::debug!("reloaded the {label} TLS cert from disk"),
                Err(e) => tracing::warn!(
                    error = %e,
                    "failed to reload the {label} TLS cert; keeping the current one"
                ),
            }
        }
    });
}

/// Resolve on SIGTERM (Kubernetes pod termination) or Ctrl-C.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c().await.ok();
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
