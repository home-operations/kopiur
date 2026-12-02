//! Process startup: [`run`] — telemetry, the kube client, the HTTP server,
//! the leader-election gate, the shared Maintenance informer, self-managed
//! webhook TLS, and finally the controller fan-out
//! ([`crate::controllers::spawn_all`]).
//!
//! [`run`] is the ordered composition; each step lives in its own submodule:
//! [`clients`] (the three kube clients), [`leadership`] (the Lease gate and the
//! loss-handling supervisor), [`streaming`] (the WatchList version probe),
//! [`informer`] (the shared Maintenance cache), [`webhook`] (self-managed TLS),
//! [`settings`] (config logging + mover env), [`rlimit`] (fd headroom).

use std::sync::Arc;

use kube::runtime::events::{Recorder, Reporter};

use crate::config;
use crate::context::Context;
use crate::controllers::spawn_all;
use crate::http::serve_http;
use crate::metrics::Metrics;
use crate::sweep;

mod clients;
mod informer;
mod leadership;
mod rlimit;
mod settings;
mod streaming;
mod webhook;

/// Build the controller manager and run every controller concurrently, plus the
/// `/metrics` server, until shutdown.
///
/// Each `Controller` wires its owned-resource watches per ADR §5.2:
/// - `SnapshotSchedule` owns `Snapshot`.
/// - `SnapshotPolicy` watches `Snapshot` (GFS retention).
/// - `Repository`/`ClusterRepository` watch discovered `Snapshot`.
/// - `Snapshot` owns `Job` + `ConfigMap` (mover run).
/// - `Restore` watches the target `PVC` (populator handshake).
pub async fn run(config: config::ControllerConfig) -> anyhow::Result<()> {
    // Install the tracing subscriber (fmt + OTLP traces/logs when configured).
    // Held for the process lifetime so buffered OTLP spans/logs flush on exit.
    // Errors only surface under KOPIUR_OTEL_STRICT; otherwise OTLP degrades to
    // fmt-only and the call succeeds.
    let _telemetry = kopiur_telemetry::init_tracing("kopiur-controller")?;

    // Widen the fd headroom before anything opens sockets (defense in depth
    // for the apiserver-outage EMFILE incident). Non-critical: degrade-and-log.
    #[cfg(unix)]
    rlimit::widen_fd_headroom();

    // Install the process-level rustls CryptoProvider before the kube client
    // builds any TLS config; without this, kube's rustls-tls backend panics with
    // "no process-level CryptoProvider available". Idempotent: ignore the error
    // if a provider is already installed (e.g. the webhook installed it).
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Metrics first: the three kube clients below each carry a
    // `kopiur_kube_client_requests_total` tower layer built from these
    // instruments (issue #382 — the apiserver load had to be attributed from
    // the apiserver's own metrics; now the controller self-reports it).
    let metrics = Metrics::new();

    // One inferred config, three clients, three connection pools — see
    // [`clients::KubeClients`] for why the exec and election clients exist.
    let clients::KubeClients {
        client,
        exec_client,
        election_client,
    } = clients::KubeClients::build(&metrics).await?;

    // The HTTP server (probes + /metrics) starts BEFORE the leader-election
    // gate: a standby replica must pass its liveness/readiness probes while it
    // waits for the Lease, or the kubelet would kill the very replica that is
    // supposed to take over on failover.
    let http_srv = tokio::spawn(serve_http(metrics.clone(), config.http_addr));

    // Leader election gate: blocks until this replica holds the Lease (or
    // degrades on a missing-RBAC 403). Everything below is leader-only work.
    let leadership = leadership::elect(&election_client, &config, &metrics).await;

    let reporter = Reporter::from("kopiur-controller");
    let recorder = Recorder::new(client.clone(), reporter);
    settings::log_resolved_config(&config);
    // Telemetry + logging env the controller passes through to mover Jobs: OTLP
    // (when a collector is configured) plus RUST_LOG / KOPIUR_LOG_FORMAT so movers
    // inherit the controller's log level and format. (Still read from the process
    // env: these names are owned by the telemetry crate and forwarded verbatim.)
    let mover_env_passthrough = settings::collect_mover_env_passthrough();
    let kopia_factory = settings::kopia_client_factory(&config);

    // Gate WatchList streaming lists on the apiserver version. kube's watcher does
    // NOT fall back from WatchList to paged lists on its own — if streaming is on
    // and the server lacks the feature, the initial `sendInitialEvents` watch fails
    // and the watcher retries the streaming path forever instead of degrading. So
    // resolve it here: on a server that predates WatchList (beta, on by default
    // from 1.32) we force paged lists regardless of config.
    let streaming_lists =
        streaming::effective_streaming_lists(&client, config.streaming_lists).await;

    let (maintenance_store, maintenance_synced) = informer::spawn_maintenance_informer(
        &client,
        &config.watch_scope,
        streaming_lists,
        &metrics,
    );

    let ctx = Arc::new(Context::new(
        client.clone(),
        exec_client,
        kopia_factory,
        metrics.clone(),
        recorder,
        config.mover_image.clone(),
        config.mover_image_overridden,
        config.mover_pull_policy,
        config.mover_image_pull_secrets.clone(),
        config.mover_service_account.clone(),
        config.mover_clusterrole.clone(),
        config.mover_role_kind,
        mover_env_passthrough,
        maintenance_store,
        maintenance_synced,
        config.operator_namespace.clone(),
        config.watch_scope.clone(),
        config.max_concurrent_delete_jobs,
        config.max_concurrent_jobs,
        config.source_pvc_deadline,
    ));

    webhook::boot_webhook_tls(&client, &config).await;

    tracing::info!("starting kopiur controllers");

    // Backstop GC for mover work-spec ConfigMaps whose Job is already gone
    // (TTL-reaped before the reconciler observed it, or left behind by operator
    // versions that never deleted them). Leader-only, like everything below the
    // election gate — a single sweeping writer.
    sweep::spawn_sweep(
        client.clone(),
        config.watch_scope.clone(),
        metrics.clone(),
        config.work_spec_sweep_interval_secs,
        config.work_spec_sweep_min_age_secs,
        // Central cache claims exist only where central execution can run.
        crate::io::central_namespace(
            config.operator_namespace.as_deref(),
            matches!(config.watch_scope, crate::config::WatchScope::Namespaced(_)),
        )
        .ok(),
    );

    let controllers = spawn_all(
        client.clone(),
        ctx,
        streaming_lists,
        config.watch_scope.clone(),
        config.reconcile_concurrency,
    );
    tracing::info!(
        reconcile_concurrency = ?config.reconcile_concurrency.map(std::num::NonZeroU16::get),
        "per-controller reconcile concurrency configured (None = unbounded)"
    );

    leadership::supervise(
        controllers,
        http_srv,
        leadership,
        &election_client,
        &metrics,
    )
    .await
}

#[cfg(test)]
mod tests;
