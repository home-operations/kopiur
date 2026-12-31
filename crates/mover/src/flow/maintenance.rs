//! The `Maintenance` flow: lease decision, `kopia maintenance run`, and the
//! best-effort post-run measurements.

use kopiur_api::{LeaseAction, lease_action};
use kopiur_kopia::{ConnectSpec, DirectClient, DirectReadClient, KopiaClient, KopiaError};
use tracing::{error, info, warn};

use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::status::{
    MaintenanceObservations, lease_blocked_body, maintenance_failed_body, maintenance_ran_body,
    patch_target_status,
};
use kopiur_mover::workspec::{self, MaintenanceOp, MoverWorkSpec};

use crate::flow::connect::connect_and_throttle;

/// How long EACH post-maintenance measurement may take before it is abandoned.
///
/// Both measurements are bounded, and neither bound is optional. Every kopia
/// call here happens AFTER `maintenance run` already succeeded, and the success
/// patch (`lastRunAt`, `ownership.claimedAt`, `LeaseOwned=True`) has not been
/// sent yet — so a call that hangs does not merely lose a metric, it loses the
/// record that maintenance ran at all: the Job sits until the
/// `activeDeadlineSeconds` backstop, is killed `Failed`, and `backoffLimit`
/// then re-runs the maintenance that had already completed. That is strictly
/// worse than the stale figures this whole change exists to fix.
///
/// A `KopiaClient` bound cannot be relied on instead: the mover only sets
/// `default_timeout` from `spec.options.operationTimeoutSecs`, which nothing in
/// the repo populates, so in practice these calls are otherwise unbounded.
///
/// The bound is per measurement rather than shared so a slow (but completing)
/// `maintenance info` cannot eat the recount's budget, and so each failure keeps
/// its own actionable log line. `kopia index list` is normally milliseconds —
/// but the repository this measurement is *for* is the unhealthy one with
/// thousands of uncompacted index blobs, which is exactly where it is slowest
/// and where a wedged object store stalls it.
const MAINTENANCE_MEASURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Measure what a just-completed maintenance run did, for
/// [`maintenance_ran_body`]. Best-effort by contract: every failure degrades to
/// "not measured" (`None`) and is logged, never propagated — the run already
/// succeeded, and a metric is not worth failing a Job over. Every call is
/// bounded by [`MAINTENANCE_MEASURE_TIMEOUT`]; see there for why that is
/// load-bearing rather than tidy.
///
/// `before` is the `maintenance info` the lease decision already read, so the
/// only extra kopia call for the reclaimed figure is the post-run one.
async fn measure_maintenance(
    client: &DirectReadClient,
    before: &kopiur_kopia::MaintenanceInfo,
) -> MaintenanceObservations {
    let after =
        match tokio::time::timeout(MAINTENANCE_MEASURE_TIMEOUT, client.maintenance_info()).await {
            Ok(Ok(after)) => Some(after),
            Ok(Err(e)) => {
                warn!(
                    class = %e.class(),
                    "maintenance succeeded but `maintenance info` failed; reclaimed bytes \
                     not recorded"
                );
                None
            }
            Err(_) => {
                warn!(
                    timeout_secs = MAINTENANCE_MEASURE_TIMEOUT.as_secs(),
                    "maintenance succeeded but `maintenance info` timed out; reclaimed bytes \
                     not recorded"
                );
                None
            }
        };
    MaintenanceObservations {
        reclaimed_bytes: after
            .as_ref()
            .and_then(|after| kopiur_kopia::reclaimed_bytes_since(before, after)),
        index_blob_count: recount_index_blobs(client).await,
    }
}

/// Re-count the repository's content-index blobs after a successful maintenance
/// run, so the repository's `IndexBlobHealth` condition stops quoting a
/// pre-compaction number (#458).
///
/// Best-effort in both directions — a kopia error and a timeout both degrade to
/// `None` ("not recounted"), which leaves the repository's existing bootstrap
/// observation standing rather than overwriting it with a guess.
async fn recount_index_blobs(client: &DirectReadClient) -> Option<i64> {
    match tokio::time::timeout(MAINTENANCE_MEASURE_TIMEOUT, client.index_blob_count()).await {
        Ok(Ok(count)) => Some(count),
        Ok(Err(e)) => {
            warn!(
                class = %e.class(),
                "maintenance succeeded but the index-blob recount failed; keeping the \
                 previous count"
            );
            None
        }
        Err(_) => {
            warn!(
                timeout_secs = MAINTENANCE_MEASURE_TIMEOUT.as_secs(),
                "maintenance succeeded but the index-blob recount timed out; keeping the \
                 previous count"
            );
            None
        }
    }
}

/// Drive a `Maintenance` run: connect, read the ownership lease, apply the
/// takeover policy, run `kopia maintenance run` when we hold the lease, and PATCH
/// the `Maintenance` `.status` directly (ADR §3.7). Returns an error (non-zero
/// exit → Job `Failed`) only when a kopia call fails; a *yield* (lease held by
/// another owner under a non-`Force` policy) is a successful no-op run.
pub(crate) async fn run_maintenance_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &MaintenanceOp,
    connect: &ConnectSpec,
) -> Result<()> {
    info!(
        backend = spec.repository.kind_str(),
        mode = ?op.mode,
        maintenance = %spec.target_ref.name,
        "running maintenance"
    );
    let (session, info) = match connect_and_read_lease(client, spec, op, connect).await {
        Ok(connected) => connected,
        Err((kopia_op, source)) => {
            return maintenance_terminal(&spec.target_ref, kopia_op, source).await;
        }
    };
    // Held by another when kopia's recorded owner is neither empty, OUR stable
    // identity, nor one of our recognized owner-format aliases (the M6
    // migration path — a repo whose managed Maintenance moved to a new lease
    // format still recognizes what it used to stamp as itself). Comparing
    // against `op.owner` (the logical lease string, never a kopia
    // user@hostname) directly was the bug that made every run on a
    // mover-bootstrapped repo yield forever.
    let held_by_other =
        kopiur_api::maintenance::lease_held_by_other(&info.owner, &op.owner, &op.owner_aliases);
    match lease_action(op.takeover_policy, held_by_other) {
        LeaseAction::Yield => {
            yield_to_lease_holder(&spec.target_ref, &info.owner).await;
            Ok(())
        }
        LeaseAction::Prompt => {
            prompt_for_takeover(&spec.target_ref, &info.owner).await;
            Ok(())
        }
        action @ (LeaseAction::Claim | LeaseAction::Takeover) => {
            run_owned_maintenance(&session, spec, op, &info, action).await
        }
    }
}

/// Shared remediation appended to both blocked outcomes of
/// [`run_maintenance_flow`]: this mover cannot tell a hand-authored Maintenance
/// from an operator-managed one (that distinction lives on the CR's
/// ownerReferences, which the work spec doesn't carry), so it is worded
/// neutrally — conditioned on "for operator-managed maintenance" rather than
/// asserted outright. Hand-authored Maintenance CRs are always honored
/// regardless of any Repository's `spec.maintenance`, so telling every reader
/// to flip `enabled: false` would be actively wrong advice for those.
const REMEDIATION: &str = "Fix: if another cluster runs maintenance, set \
     spec.maintenance.enabled: false on the other clusters; to take ownership here, set \
     ownership.takeoverPolicy: Force once";

/// Connect, assume the stable lease identity, and read the current lease
/// holder, returned with the session. A failure is the failing kopia invocation
/// and its error, for [`maintenance_terminal`].
async fn connect_and_read_lease(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &MaintenanceOp,
    connect: &ConnectSpec,
) -> std::result::Result<(DirectClient, kopiur_kopia::MaintenanceInfo), (KopiaOp, KopiaError)> {
    // Connect first: for object stores this pod is the only place with repo
    // access, which is exactly why the lease decision is made here.
    // Connect AND cap, as one operation (`connect_and_throttle`): a full
    // maintenance rewrites and drops blobs, so it is exactly the kind of backend
    // traffic `moverDefaults.throttle` exists to bound.
    let session = match connect_and_throttle(client, connect, spec.cache, &spec.throttle).await {
        Ok(session) => session,
        Err(e) => {
            return Err(e.into_kopia(KopiaOp::MaintenanceConnect));
        }
    };

    // Assume the STABLE lease-derived client identity before anything else:
    // this pod's own user@hostname is ephemeral (a fresh pod every run), so
    // kopia's recorded owner can only ever be compared against — and claimed
    // as — the stable identity. (kopia 0.23 has no identity override at
    // connect; `repository set-client` flips it post-connect.)
    let (lease_user, lease_host) = kopiur_api::maintenance::kopia_lease_identity(&op.owner);
    if let Err(e) = session
        .repository_set_client_identity(&lease_user, &lease_host)
        .await
    {
        return Err((KopiaOp::MaintenanceSetClient, e));
    }

    // Read the current lease holder. The takeover policy is applied by the
    // caller, [`run_maintenance_flow`], against what this returns.
    match session.maintenance_info().await {
        Ok(info) => Ok((session, info)),
        Err(e) => Err((KopiaOp::MaintenanceInfo, e)),
    }
}

/// [`LeaseAction::Yield`]: the lease is held by another owner and
/// `takeoverPolicy` is `Never` — report it and stand down.
async fn yield_to_lease_holder(target: &workspec::TargetRef, owner: &str) {
    patch_target_status(
        target,
        &lease_blocked_body(
            owner,
            kopiur_api::maintenance::LEASE_HELD_BY_OTHER_REASON,
            &format!(
                "maintenance lease held by {owner} and takeoverPolicy is Never. {REMEDIATION}"
            ),
        ),
    )
    .await;
    info!(owner = %owner, "maintenance lease held by another owner; yielding");
}

/// [`LeaseAction::Prompt`]: the lease is held and the policy asks for an
/// explicit takeover — report it and stand down.
async fn prompt_for_takeover(target: &workspec::TargetRef, owner: &str) {
    patch_target_status(
        target,
        &lease_blocked_body(
            owner,
            kopiur_api::maintenance::LEASE_TAKEOVER_PROMPT_REASON,
            &format!("maintenance lease held by {owner}. {REMEDIATION}"),
        ),
    )
    .await;
    info!(owner = %owner, "maintenance lease held; prompting for takeover");
}

/// The lease is ours (claimed or taken over): run maintenance, measure it, and
/// PATCH the success.
async fn run_owned_maintenance(
    client: &DirectClient,
    spec: &MoverWorkSpec,
    op: &MaintenanceOp,
    info: &kopiur_kopia::MaintenanceInfo,
    action: LeaseAction,
) -> Result<()> {
    // Claim kopia's maintenance ownership for THIS pod's identity first.
    // kopia rejects `maintenance run` from anyone but the designated owner,
    // and a repo the controller bootstrapped in-process is owned by the
    // controller's identity — so without this the run fails with
    // "maintenance must be run by designated user: …". The operator's own
    // lease (decided by `run_maintenance_flow` via op.owner/takeover_policy) is the real
    // coordination; this just satisfies kopia's per-connection guard.
    if let Err(e) = client.maintenance_set_owner_me().await {
        return maintenance_terminal(&spec.target_ref, KopiaOp::MaintenanceSetOwner, e).await;
    }
    if let Err(e) = client.maintenance_run(op.mode).await {
        return maintenance_terminal(&spec.target_ref, KopiaOp::MaintenanceRun, e).await;
    }
    // The run itself succeeded; everything below is MEASUREMENT and is
    // strictly best-effort. `kopia maintenance run` prints nothing
    // machine-readable, so the only way to learn what it reclaimed is to
    // diff the per-task run history it appended to the schedule blob
    // against the pre-run `info` the caller read for the lease decision (which
    // makes "before" free). A failure here must never turn a successful
    // maintenance run into a failed Job — it would make the operator
    // retry work that already completed.
    let observations = measure_maintenance(client, info).await;
    patch_target_status(
        &spec.target_ref,
        &maintenance_ran_body(op, &chrono::Utc::now(), &observations),
    )
    .await;
    info!(
        ?action,
        mode = ?op.mode,
        reclaimed_bytes = ?observations.reclaimed_bytes,
        index_blobs = ?observations.index_blob_count,
        "maintenance run succeeded"
    );
    Ok(())
}

/// A terminal maintenance failure: kopia invocation `op` failed with `source`.
/// PATCHes the byte-stable `MaintenanceFailed` condition naming the real step
/// ([`maintenance_failed_body`]), logs at error level with the class, and
/// returns the typed error so the Job fails.
async fn maintenance_terminal(
    target: &workspec::TargetRef,
    op: KopiaOp,
    source: KopiaError,
) -> Result<()> {
    patch_target_status(target, &maintenance_failed_body(op, &source)).await;
    let err = MoverError::Kopia { op, source };
    error!(class = %err.kopia_class(), "{err}");
    Err(err)
}
