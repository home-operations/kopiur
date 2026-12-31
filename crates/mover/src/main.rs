//! kopiur-mover: the per-`Snapshot`/`Restore` Job binary (ADR §4.10).
//!
//! Flow:
//! 1. Parse the CLI ([`MoverCli`]: `ready` / `serve [path]` / run-once with an
//!    optional work-spec path, env fallback), parse [`MoverWorkSpec`].
//! 2. Build a [`KopiaClient`], connect to the repository.
//! 3. Run the operation (backup / restore / snapshot-delete), emitting periodic
//!    progress PATCHes (interval configurable via the work spec).
//! 4. PATCH a terminal success/failure status onto the CR `.status` subresource
//!    via `kube::Api::patch_status`. On failure, write a structured failure
//!    block and exit non-zero.
//!
//! The pure mapping layer (work spec parsing, KopiaError → FailureBlock,
//! SnapshotCreateResult → status) lives in [`workspec`] and [`status`] and is
//! fully unit-tested without a cluster. The kube interaction here is
//! intentionally thin and best-effort.
//!
//! The per-operation flows live in [`flow`]; this file is the entrypoint, the
//! run-once dispatch, the kopia-client builder they all start from, the work
//! spec loading, and the run's metrics.

mod flow;

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser as _;
use kopiur_kopia::KopiaClient;
use tracing::{error, info};

use kopiur_mover::cli::{MoverCli, MoverCommand};
use kopiur_mover::env::WORK_SPEC_PATH;
use kopiur_mover::error::{Result, SpecError};
use kopiur_mover::workspec::{MoverWorkSpec, Operation};

use flow::bootstrap::run_bootstrap_flow;
use flow::browse::run_browse_session_flow;
use flow::cache::{cache_root, scrub_legacy_cache_volume};
use flow::connect::{PreparedConnect, prepare_connect};
use flow::generic::run_generic_flow;
use flow::maintenance::run_maintenance_flow;
use flow::replicate::run_replicate_flow;
use flow::serve::run_serve;
use flow::snapshot_replicate::run_snapshot_replicate_flow;
use flow::verify::run_verify_flow;

fn main() -> std::process::ExitCode {
    let cli = MoverCli::parse();
    match &cli.command {
        // Readiness-probe mode, BEFORE the work-spec loading path: a
        // browse-session pod's readinessProbe execs `kopiur-mover ready` (the
        // distroless image has no shell to `test -f` with), which must exit 0
        // iff the session marker exists. The decision itself is the pure
        // `session_ready`.
        Some(MoverCommand::Ready) => {
            if session_ready(std::path::Path::new(kopiur_mover::env::READY_MARKER)) {
                std::process::ExitCode::SUCCESS
            } else {
                std::process::ExitCode::FAILURE
            }
        }
        // `mover serve [path]` runs the long-lived kopia web UI. The serve path
        // connects then `exec`s kopia, replacing this process, so it never
        // returns on success.
        Some(MoverCommand::Serve { spec }) => run_serve(spec.clone(), cli.kopia_binary()),
        // No subcommand: a run-once operation, selected by the work-spec JSON.
        None => {
            let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
            match runtime.block_on(run(&cli)) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(e) => {
                    error!(error = %e, "mover run failed");
                    std::process::ExitCode::FAILURE
                }
            }
        }
    }
}

/// The kopia-client builder every mover client starts from: the binary
/// override and the run's operation timeout. The kopia builder itself turns the
/// update check off; config/cache pinning is per client (the serve path
/// inherits all of it from the pod environment, so it passes no timeout and
/// sets nothing else).
fn base_client_builder(
    kopia_binary: Option<&str>,
    timeout: Option<Duration>,
) -> kopiur_kopia::KopiaClientBuilder {
    let builder = KopiaClient::builder();
    let builder = match kopia_binary {
        Some(bin) => builder.binary(bin),
        None => builder,
    };
    match timeout {
        Some(t) => builder.default_timeout(t),
        None => builder,
    }
}

/// The work spec's per-invocation kopia timeout (`options.operationTimeoutSecs`).
fn spec_timeout(spec: &MoverWorkSpec) -> Option<Duration> {
    spec.options.operation_timeout_secs.map(Duration::from_secs)
}

/// Whether the browse-session readiness marker exists — the entire decision the
/// `kopiur-mover ready` probe mode maps to an exit code. Pure over the path so
/// it is unit-testable.
fn session_ready(marker: &std::path::Path) -> bool {
    marker.exists()
}

/// Run the work spec's operation. `connect` is an error when the backend's
/// credentials could not be written, or a kopia server cannot be used as asked. The
/// flows that work through a server report that where their controller reads it; the
/// others end the run with it, their controllers reading the failed Job.
///
/// What needs the repository's storage takes a [`ConnectSpec`](kopiur_kopia::ConnectSpec),
/// which a kopia server cannot give it.
async fn dispatch(
    cli: &MoverCli,
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    connect: Result<PreparedConnect>,
) -> Result<()> {
    // Bootstrap owns its own connect/create lifecycle (and reports via a
    // result ConfigMap, not the CR status); every other operation connects
    // first, then runs with periodic progress PATCHes.
    let operation = spec.operation.kind_str();
    match &spec.operation {
        Operation::BootstrapRepository(op) => {
            run_bootstrap_flow(
                client,
                spec,
                op,
                connect,
                cli.result_configmap(),
                cli.kopia_binary(),
            )
            .await
        }
        // Maintenance, like bootstrap, owns its own connect lifecycle: the
        // lease decision needs `kopia maintenance info`, which requires repo
        // access the controller does not have for object stores (ADR §3.7/§5.4).
        Operation::Maintenance(op) => {
            run_maintenance_flow(client, spec, op, connect?.direct(operation)?).await
        }
        // Verify, like maintenance, owns its own connect lifecycle and PATCHes
        // the SnapshotPolicy `.status` directly (ADR-0005 §4).
        Operation::Verify(op) => run_verify_flow(client, spec, op, connect).await,
        // Replicate connects to the source, then `repository sync-to` the
        // destination; PATCHes the RepositoryReplication `.status` (ADR-0005 §13(d)).
        Operation::Replicate(op) => {
            run_replicate_flow(client, spec, op, connect?.direct(operation)?).await
        }
        // SnapshotReplicate owns a DUAL connect lifecycle (source read-only
        // + destination read-write under separate kopia configs) and builds
        // its own clients, so the generic `client` is not used; PATCHes the
        // SnapshotReplication `.status`.
        Operation::SnapshotReplicate(op) => {
            let connect = connect?;
            run_snapshot_replicate_flow(spec, op, connect.direct(operation)?, cli.kopia_binary())
                .await
        }
        // BrowseSession owns its own (read-only) connect lifecycle and has
        // no status to PATCH — its targetRef names nothing the controller
        // owns; the CLI surfaces failures from the pod logs.
        Operation::BrowseSession(op) => run_browse_session_flow(client, spec, op, &connect?).await,
        // Everything else shares ONE lifecycle: connect, apply the
        // repository throttle, then run with periodic progress PATCHes.
        //
        // Listed variant by variant, NOT `_ =>`. The catch-all that used to
        // stand here is exactly how #374 shipped: every flow above owns its
        // own connect, and because the throttle lived only in this arm, a
        // `moverDefaults.throttle` the controller faithfully put on the wire
        // was silently inert for six of them. A new operation must now
        // decide its throttle story to compile.
        //
        // `SnapshotDeleteBatch` and `SnapshotPin` reach here with a
        // `Default` (empty) throttle from their controllers, so
        // `apply_repository_throttle` is a no-op for them today — that is a
        // controller-side gap, deliberately out of scope for this change.
        //
        // The connect MODE is not decided here: it is
        // `Operation::repository_access`, exhaustive over every variant and
        // the same value the controller mounts a filesystem repository by.
        // A restore (full or partial) reads through a read-only mount, and
        // a read-write connect over it fails once kopia auto-compacts the
        // manifest set on load (see `RepositoryAccess`).
        Operation::Snapshot(_)
        | Operation::Restore(_)
        | Operation::PartialRestore(_)
        | Operation::SnapshotDelete(_)
        | Operation::SnapshotDeleteBatch(_)
        | Operation::SnapshotPin(_) => {
            run_generic_flow(client, spec, connect, cli.result_configmap()).await
        }
    }
}

async fn run(cli: &MoverCli) -> Result<()> {
    // Tracing subscriber (fmt + OTLP traces/logs when configured). The mover is a
    // short-lived Job, so OTLP push is the right model for its metrics — we flush
    // both before returning.
    let _telemetry = kopiur_telemetry::init_tracing("kopiur-mover")?;
    let metrics = MoverMetrics::new();

    // Install the process-level rustls CryptoProvider before building any kube
    // client (the rustls-tls backend panics without it). Idempotent.
    let _ = rustls::crypto::ring::default_provider().install_default();

    scrub_legacy_cache_volume(&cache_root());

    let spec = resolve_work_spec(cli.work_spec.clone())?;
    let operation = spec.operation.kind_str().to_string();
    info!(
        operation = %operation,
        target = %spec.target_ref.name,
        namespace = %spec.target_ref.namespace,
        "loaded work spec"
    );

    let client = base_client_builder(cli.kopia_binary(), spec_timeout(&spec)).build();

    let started = std::time::Instant::now();
    // Build the connect once, materializing any file-based backend credentials
    // (SFTP key/known_hosts, GCS service-account JSON, rclone.conf) from the
    // environment, or a kopia server's CA bundle from the work spec, into files the
    // kopia subprocess can read. Every flow below connects with what is prepared here.
    let connect = prepare_connect(&spec);
    if let Err(e) = &connect {
        error!(error = %e, "could not prepare the repository connect");
    }
    let result = dispatch(cli, &client, &spec, connect).await;

    // Push the operation outcome metric, then flush OTLP before the Job exits.
    let outcome = if result.is_ok() {
        "succeeded"
    } else {
        "failed"
    };
    metrics.record(&operation, outcome, started.elapsed().as_secs_f64());
    metrics.shutdown();

    result
}

/// Mover metrics, pushed over OTLP (when configured) before the Job exits. The
/// Prometheus pull endpoint is irrelevant for a short-lived Job, so this only
/// adds value with `OTEL_EXPORTER_OTLP_ENDPOINT` set.
struct MoverMetrics {
    provider: kopiur_telemetry::MetricsProvider,
    operations: opentelemetry::metrics::Counter<u64>,
    duration: opentelemetry::metrics::Histogram<f64>,
}

impl MoverMetrics {
    fn new() -> Self {
        let provider = kopiur_telemetry::MetricsProvider::new("kopiur-mover");
        let m = provider.meter();
        let operations = m
            .u64_counter("kopiur_mover_operations")
            .with_description("Total mover operations by kind and result.")
            .build();
        let duration = m
            .f64_histogram("kopiur_mover_operation_duration_seconds")
            .with_description("Mover operation wall-clock duration in seconds.")
            .build();
        MoverMetrics {
            provider,
            operations,
            duration,
        }
    }

    fn record(&self, operation: &str, result: &str, seconds: f64) {
        use opentelemetry::KeyValue;
        let attrs = [
            KeyValue::new("operation", operation.to_string()),
            KeyValue::new("result", result.to_string()),
        ];
        self.operations.add(1, &attrs);
        self.duration.record(seconds, &attrs);
    }

    fn shutdown(&self) {
        self.provider.shutdown();
    }
}

/// Load the run-once work spec. Resolution order:
/// 1. a positional path arg (manual/debug invocations),
/// 2. the INLINE JSON in [`env::WORK_SPEC`] (how the controller passes it —
///    embedded in the Job env so the run is one self-cleaning object, #224),
/// 3. a file at [`env::WORK_SPEC_PATH`] (legacy ConfigMap-mounting Jobs).
///
/// The env fallbacks are deliberately manual (not clap `#[arg(env)]`) — see
/// [`kopiur_mover::cli`].
fn resolve_work_spec(arg: Option<PathBuf>) -> Result<MoverWorkSpec> {
    if let Some(arg) = arg {
        return load_work_spec(&arg);
    }
    if let Ok(inline) = std::env::var(kopiur_mover::env::WORK_SPEC) {
        return serde_json::from_str(&inline).map_err(|source| {
            SpecError::WorkSpecParse {
                path: PathBuf::from(format!("${}", kopiur_mover::env::WORK_SPEC)),
                source,
            }
            .into()
        });
    }
    if let Ok(env) = std::env::var(WORK_SPEC_PATH) {
        return load_work_spec(&PathBuf::from(env));
    }
    Err(SpecError::WorkSpecPathMissing.into())
}

fn load_work_spec(path: &PathBuf) -> Result<MoverWorkSpec> {
    let raw = std::fs::read_to_string(path).map_err(|source| SpecError::WorkSpecRead {
        path: path.clone(),
        source,
    })?;
    let spec: MoverWorkSpec =
        serde_json::from_str(&raw).map_err(|source| SpecError::WorkSpecParse {
            path: path.clone(),
            source,
        })?;
    Ok(spec)
}

#[cfg(test)]
mod tests;
