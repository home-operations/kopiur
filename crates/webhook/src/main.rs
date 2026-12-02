//! kopiur admission webhook server (ADR-0003 §5.3).
//!
//! Serves the admission router over HTTPS when TLS cert/key paths are provided
//! (flags with env fallback, see [`kopiur_webhook::config::WebhookArgs`]),
//! otherwise over plain HTTP (for in-cluster use behind a service mesh, or for
//! local testing) with a loud warning. TLS is entirely runtime-gated, so the
//! binary builds and starts without any cert files present.
//!
//! Configuration (flag > env > default):
//! - `--addr`     / `KOPIUR_WEBHOOK_ADDR`     bind address (default `[::]:8443`).
//! - `--tls-cert` / `KOPIUR_WEBHOOK_TLS_CERT` PEM cert chain path (enables TLS with the key).
//! - `--tls-key`  / `KOPIUR_WEBHOOK_TLS_KEY`  PEM private key path.
//! - `RUST_LOG`                               tracing filter (default `info`).

use clap::Parser as _;
use kopiur_serve::{TlsFiles, serve_http, serve_tls};
use kopiur_webhook::app;
use kopiur_webhook::config::{TLS_RELOAD_INTERVAL, WebhookArgs};
use std::path::Path;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Parse first: a bad flag/env value must fail the process with clap's
    // actionable message before any subsystem starts.
    let args = WebhookArgs::parse();

    // Tracing subscriber (fmt + OTLP traces/logs when configured). Held for the
    // process lifetime so buffered OTLP data flushes on shutdown.
    let _telemetry = kopiur_telemetry::init_tracing("kopiur-webhook")?;

    // Install the ring crypto provider for rustls (required before building any
    // rustls ServerConfig). Ignore the error if a provider is already installed.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let addr = args.addr;

    // Best-effort kube client. If unavailable (no kubeconfig / not in-cluster), the
    // webhook still serves; ClusterRepository tenancy checks then fail closed.
    let client = match kube::Client::try_default().await {
        Ok(c) => {
            tracing::info!("connected kube client for ClusterRepository tenancy resolution");
            Some(c)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "no Kubernetes client; ClusterRepository access checks will deny"
            );
            None
        }
    };

    let router = app(client);

    match (args.tls_cert, args.tls_key) {
        (Some(cert), Some(key)) => {
            tracing::info!(%addr, cert, key, "serving admission webhook over HTTPS");
            // Hot-reload the serving cert so an operator-rotated leaf (the
            // `webhook.tls.mode: self` path: the controller rewrites the mounted
            // Secret, which the kubelet syncs into these files) is served without
            // a pod restart. A reload failure (e.g. mid-write files) keeps the
            // current config and is retried next tick — never fatal.
            let tls = TlsFiles {
                cert: Path::new(&cert),
                key: Path::new(&key),
                reload_every: TLS_RELOAD_INTERVAL,
            };
            let bind_error = format!(
                "could not bind the webhook TLS server to {addr}. Fix: if IPv6 is disabled, \
                 set KOPIUR_WEBHOOK_ADDR=0.0.0.0:{} (via webhook.extraEnv)",
                addr.port()
            );
            serve_tls(addr, router, tls, &bind_error, "webhook").await
        }
        _ => {
            tracing::warn!(
                %addr,
                "KOPIUR_WEBHOOK_TLS_CERT/KEY not set: serving admission webhook over plain HTTP; \
                 the API server requires HTTPS, so this only works behind a TLS-terminating mesh \
                 or for local testing"
            );
            let bind_error = format!(
                "could not bind the webhook server to {addr}. Fix: if IPv6 is disabled, set \
                 KOPIUR_WEBHOOK_ADDR=0.0.0.0:{} (via webhook.extraEnv)",
                addr.port()
            );
            serve_http(addr, router, &bind_error).await
        }
    }
}
