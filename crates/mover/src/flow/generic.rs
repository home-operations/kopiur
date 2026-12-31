//! The shared lifecycle of the operations without a flow of their own
//! (snapshot, restore, partial restore, delete, batch delete, pin): connect +
//! throttle, run with periodic progress PATCHes, report the terminal outcome.

use std::time::Duration;

use kopiur_kopia::{KopiaClient, ReadSession, WriteSession};
use tracing::{error, info};

use kopiur_mover::batch_delete::BatchDeleteResult;
use kopiur_mover::error::{KopiaOp, RestoreError, Result, ServerRunError};
use kopiur_mover::status::{StatusReporter, StatusUpdate};
use kopiur_mover::workspec::{MoverWorkSpec, Operation};

use crate::flow::connect::{FlowRoute, OpenRepository, OpenRoute, PreparedConnect, open};
use crate::flow::delete::{batch_scope, delete_batch, delete_one, publish_batch_result};
use crate::flow::kopia;
use crate::flow::pin::run_pin;
use crate::flow::restore::run_restore;
use crate::flow::snapshot::run_snapshot;

/// The shared lifecycle of the operations without a flow of their own
/// (snapshot, restore, partial restore, delete, batch delete, pin): connect
/// with the operation's own access (`Operation::repository_access`) and
/// apply the repository throttle as one step, then run with periodic progress
/// PATCHes and report the terminal outcome.
pub(crate) async fn run_generic_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    connect: Result<PreparedConnect>,
    result_configmap: Option<&str>,
) -> Result<()> {
    // A best-effort status reporter. If we cannot build a kube client
    // (e.g. running outside a cluster), we log instead of failing.
    // SnapshotDeleteBatch's targetRef names the Job itself — nothing
    // the controller owns — and the mover is deliberately NOT granted
    // RBAC to PATCH it, so hand-select the log-only reporter for it:
    // a PATCH must never even be attempted, not just best-effort
    // degraded (this selection is hand-wired, not compiler-enforced —
    // see `wants_log_only_reporter`).
    let reporter = if wants_log_only_reporter(&spec.operation) {
        StatusReporter::log_only(spec.target_ref.clone())
    } else {
        StatusReporter::try_new(spec).await
    };
    let (update, outcome) =
        run_to_terminal(client, spec, connect, &reporter, result_configmap).await;
    reporter.report(&update).await;
    match &outcome {
        Ok(()) => info!(
            phase = update.phase.as_deref().unwrap_or("done"),
            "operation succeeded"
        ),
        Err(err) => error!(
            class = %err.kopia_class(),
            retry = err.retry_recommended(),
            "kopia operation failed terminally"
        ),
    }
    outcome
}

/// Connect, throttle and run the operation, up to but not including the terminal
/// report: the update to PATCH, and what the process exits with. The same
/// [`MoverError`](kopiur_mover::error::MoverError) that built a failure's `status.failure` block (class, stderr
/// tail, retry hint) is the error returned — no stringly re-wrap.
///
/// `connect` is an error when the backend's credential files could not be
/// written. That is the run's failure like any other, so it is reported as one.
pub(crate) async fn run_to_terminal(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    connect: Result<PreparedConnect>,
    reporter: &StatusReporter,
    result_configmap: Option<&str>,
) -> (StatusUpdate, Result<()>) {
    let started_at = chrono::Utc::now();
    let ran = match connect {
        Err(e) => Err(e),
        Ok(connect) => {
            connect_and_execute(client, spec, &connect, reporter, result_configmap).await
        }
    };
    let (update, outcome) = match ran {
        Ok(update) => (update, Ok(())),
        Err(err) => (
            StatusUpdate::failed_mover(&err, chrono::Utc::now()),
            Err(err),
        ),
    };
    if records_restore_timing(&spec.operation) {
        (update.with_restore_timing(started_at), outcome)
    } else {
        (update, outcome)
    }
}

/// Connect AND throttle as one operation (see [`open`]), then run the operation.
async fn connect_and_execute(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    connect: &PreparedConnect,
    reporter: &StatusReporter,
    result_configmap: Option<&str>,
) -> Result<StatusUpdate> {
    let repository = open(client, connect, spec)
        .await
        .map_err(|e| e.into_mover_error(KopiaOp::RepositoryConnect))?;
    match &repository {
        OpenRoute::Direct(repository) => {
            execute(repository, spec, reporter, result_configmap).await
        }
        OpenRoute::Server(repository) => {
            execute(repository, spec, reporter, result_configmap).await
        }
    }
}

/// Run the operation with a session that can do no more than its access allows.
async fn execute<R: FlowRoute>(
    repository: &OpenRepository<R>,
    spec: &MoverWorkSpec,
    reporter: &StatusReporter,
    result_configmap: Option<&str>,
) -> Result<StatusUpdate> {
    match repository {
        OpenRepository::ReadWrite(session) => {
            let operation = run_operation(session, spec, reporter, result_configmap);
            with_progress(operation, spec, reporter).await
        }
        OpenRepository::ReadOnly(session) => {
            with_progress(run_read_operation(session, spec, reporter), spec, reporter).await
        }
    }
}

/// Whether this run's CR is a `Restore`, whose `status.timing` the mover's own
/// clock fills. A `Snapshot`'s comes from its kopia manifest. Exhaustive.
fn records_restore_timing(op: &Operation) -> bool {
    match op {
        Operation::Restore(_) | Operation::PartialRestore(_) => true,
        Operation::Snapshot(_)
        | Operation::SnapshotDelete(_)
        | Operation::SnapshotDeleteBatch(_)
        | Operation::SnapshotPin(_)
        | Operation::BootstrapRepository(_)
        | Operation::Maintenance(_)
        | Operation::Verify(_)
        | Operation::Replicate(_)
        | Operation::BrowseSession(_)
        | Operation::SnapshotReplicate(_) => false,
    }
}

/// Whether `run()`'s generic connect+execute path must hand-select the
/// log-only status reporter instead of `StatusReporter::try_new`'s
/// best-effort kube-client attempt. There is no compiler-enforced link
/// between an [`Operation`] variant and its reporter (unlike the exhaustive
/// `run_operation`/`kind_str` matches), so this hand-wired selection is
/// pulled out to be unit-testable on its own.
///
/// Only [`Operation::SnapshotDeleteBatch`] wants this: its `targetRef` names
/// the Job itself (nothing the controller owns), and the mover is
/// deliberately not granted RBAC to PATCH it.
pub(crate) fn wants_log_only_reporter(op: &Operation) -> bool {
    matches!(op, Operation::SnapshotDeleteBatch(_))
}

/// Drive the work-spec operation `op`, emitting periodic "Running" updates while
/// kopia works. Returns the terminal success update or the kopia error.
async fn with_progress(
    op: impl Future<Output = Result<StatusUpdate>>,
    spec: &MoverWorkSpec,
    reporter: &StatusReporter,
) -> Result<StatusUpdate> {
    let interval = Duration::from_secs(spec.options.progress_interval_secs.max(1));

    // Tick progress alongside the operation.
    tokio::pin!(op);

    let mut ticker = tokio::time::interval(interval);
    // First tick fires immediately; skip reporting until the period elapses.
    ticker.tick().await;

    loop {
        tokio::select! {
            result = &mut op => return result,
            _ = ticker.tick() => {
                // A phase-less heartbeat: the controller owns every in-flight
                // phase (and never reads the mover's), so asserting one here only
                // risks a value the target CR's enum forbids — the Restore
                // "Running" 422 this replaced.
                reporter
                    .report(&StatusUpdate::progress(chrono::Utc::now()))
                    .await;
            }
        }
    }
}

/// Dispatch on the operation kind. Exhaustive `match` — a new [`Operation`]
/// variant fails to compile until handled (the project's type-safety thesis).
///
/// A batch delete also writes what became of each member to `result_configmap`.
pub(crate) async fn run_operation<R: FlowRoute>(
    client: &WriteSession<R>,
    spec: &MoverWorkSpec,
    reporter: &StatusReporter,
    result_configmap: Option<&str>,
) -> Result<StatusUpdate> {
    match &spec.operation {
        Operation::Snapshot(op) => run_snapshot(client, spec, op).await,
        Operation::Restore(_) | Operation::PartialRestore(_) => {
            run_read_operation(client, spec, reporter).await
        }
        Operation::SnapshotDelete(op) => {
            // Delete the recorded snapshot, self-healing a stale id via its
            // anchor. Space reclamation (maintenance) is a separate concern
            // owned by the Maintenance CRD, not the mover.
            delete_one(client, &op.snapshot_id, &op.anchor)
                .await
                .map_err(kopia(KopiaOp::SnapshotDelete))?;
            Ok(StatusUpdate::succeeded(chrono::Utc::now()))
        }
        Operation::SnapshotDeleteBatch(op) => {
            let scope = batch_scope(spec, result_configmap).await?;
            // Published before the verdict: a refused member fails the Job, and the
            // controller needs to know which one it was.
            let publish = async |result: &BatchDeleteResult, write| {
                publish_batch_result(spec, result, result_configmap, write).await
            };
            delete_batch(client, op, scope, &publish).await?.verdict()?;
            Ok(StatusUpdate::succeeded(chrono::Utc::now()))
        }
        Operation::SnapshotPin(op) => run_pin(client, spec, op).await,
        // Bootstrap, Maintenance, and Verify are dispatched in `run()` before the
        // connect+execute path; they own their own connect lifecycle and never
        // reach here. Named explicitly (not `_`) so a future Operation variant
        // still fails to compile until handled (ADR §5.5).
        Operation::BootstrapRepository(_) => {
            unreachable!(
                "BootstrapRepository is handled by run_bootstrap_flow, not run_operation()"
            )
        }
        Operation::Maintenance(_) => {
            unreachable!("Maintenance is handled by run_maintenance_flow, not run_operation()")
        }
        Operation::Verify(_) => {
            unreachable!("Verify is handled by run_verify_flow, not run_operation()")
        }
        Operation::Replicate(_) => {
            unreachable!("Replicate is handled by run_replicate_flow, not run_operation()")
        }
        Operation::BrowseSession(_) => {
            unreachable!("BrowseSession is handled by run_browse_session_flow, not run_operation()")
        }
        Operation::SnapshotReplicate(_) => {
            unreachable!(
                "SnapshotReplicate is handled by run_snapshot_replicate_flow, not run_operation()"
            )
        }
    }
}

/// The operations that only read the repository. Their CR's repository may be
/// mounted read-only, so they run on whatever access the connection has. Any other
/// operation got a read-only connection because its repository is `mode: ReadOnly`,
/// and is refused.
async fn run_read_operation<R: FlowRoute>(
    client: &ReadSession<R>,
    spec: &MoverWorkSpec,
    reporter: &StatusReporter,
) -> Result<StatusUpdate> {
    match &spec.operation {
        Operation::Restore(op) => run_restore(client, op, reporter).await,
        // #689: the selection rides its own variant so an older mover fails
        // closed on it (see `Operation::PartialRestore`). A malformed one — no
        // paths, or a stream target — must fail here too, never degrade into a
        // whole-root restore of a live volume.
        Operation::PartialRestore(op) => {
            match kopiur_mover::workspec::partial_restore_problem(op) {
                Some(reason) => Err(RestoreError::PartialRestoreInvalid { reason }.into()),
                None => run_restore(client, op, reporter).await,
            }
        }
        Operation::Snapshot(_)
        | Operation::SnapshotDelete(_)
        | Operation::SnapshotDeleteBatch(_)
        | Operation::SnapshotPin(_)
        | Operation::BootstrapRepository(_)
        | Operation::Maintenance(_)
        | Operation::Verify(_)
        | Operation::Replicate(_)
        | Operation::BrowseSession(_)
        | Operation::SnapshotReplicate(_) => Err(ServerRunError::ReadOnlyRepository {
            operation: spec.operation.kind_str(),
        }
        .into()),
    }
}
