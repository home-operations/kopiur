//! This schedule's children population (fetched once per reconcile) and its
//! best-effort upkeep: the failed-history bound (shared with the policy's
//! failed-manual bound), the `onScheduleDelete` propagation, and the terminal
//! time every history ordering keys on.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use kube::api::{Patch, PatchParams};
use kube::{Api, ResourceExt};

use kopiur_api::common::{ScheduleDeletePolicy, repo_key};
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::{Snapshot, SnapshotSchedule};

use crate::context::Context;
use crate::error::Result;
use crate::io;
#[cfg(doc)]
use kopiur_api::snapshot_schedule::effective_on_schedule_delete;

/// This schedule's produced `Snapshot` children (the `SCHEDULE_LABEL`
/// population), fetched ONCE per reconcile and shared by the failed-history
/// prune, the `onScheduleDelete` propagation, and the concurrency gate (#382
/// M1 — these were previously three byte-identical LISTs per reconcile).
///
/// Served from the Snapshot reflector store when synced, live LIST otherwise
/// (#382 M3 via [`io::snapshot_children`] — namespace AND label filtered, C4).
/// The Forbid concurrency gate keeps failing CLOSED: a cold store falls
/// through to the live LIST, and a live-LIST error propagates to the gate
/// exactly as its own LIST error did before — an unavailable population is
/// never read as "no active runs".
pub(super) async fn schedule_children(
    ctx: &Context,
    namespace: &str,
    schedule: &str,
) -> Result<Vec<Snapshot>> {
    io::snapshot_children(ctx, namespace, crate::consts::SCHEDULE_LABEL, schedule).await
}

/// A Snapshot's terminal time — the one ordering key for Failed-history pruning,
/// policy pruning and the consecutive-failures streak: `status.timing.endTime`
/// when present and parseable, else `metadata.creationTimestamp`. `None` only
/// when neither is usable.
pub(crate) fn snapshot_terminal_time(s: &Snapshot) -> Option<DateTime<Utc>> {
    s.status
        .as_ref()
        .and_then(|st| st.timing.as_ref())
        .and_then(|t| t.end_time.as_deref())
        .and_then(kopiur_api::common::parse_rfc3339_utc)
        .or_else(|| {
            s.creation_timestamp()
                .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        })
}

/// **Pure.** Names of the `Failed` snapshots to delete so at most `limit` (the
/// newest, by terminal time) are retained PER REPOSITORY. Skips snapshots
/// already terminating. Mirrors `snapshot_policy::backups_to_delete` (GFS
/// retention) but for failures.
///
/// **Bucketing is by REPOSITORY ONLY** (the mint-time `spec.repository` pin's
/// [`repo_key`]; unpinned rows share one bucket), deliberately NOT by source:
/// single-repo and `pvcSelector` populations are all unpinned, so they land in
/// the one "" bucket — today's flat behavior byte-identical (bucketing by
/// source here would have 20×'d the retained failure rows for a 20-PVC
/// fan-out). What the repo dimension prevents is cross-repo eviction: with two
/// repositories, an outage of repo B fails every B child each slot, and a flat
/// bound would evict repo A's (rarer, still-diagnostic) failure records while
/// keeping only B's flood.
///
/// **Data-safety:** never prunes a `Failed` snapshot that owns a kopia snapshot
/// (`status.snapshot` set) — a backup can end `Failed` *after* its kopia snapshot
/// was created (e.g. an `afterSnapshot` hook aborts), and deleting that CR under the
/// default `Delete` policy would run `kopia snapshot delete` and destroy a real,
/// recoverable backup. Those CRs are kept; only artifact-less failures (preflight,
/// pre-snapshot errors) are history-bounded here.
///
/// **Fold guard (#871):** a row past the bound is only pruned once
/// `folded_through` says its outcome is already recorded (the schedule passes
/// [`super::outcome::schedule_folded_through`]). A row failing the guard is
/// simply kept this pass, so a failure is never erased before it is counted.
pub(crate) fn failed_snapshots_to_prune(
    snapshots: &[Snapshot],
    limit: u32,
    folded_through: impl Fn(&Snapshot) -> bool,
) -> Vec<String> {
    failed_rows_to_prune(snapshots.iter(), limit, folded_through)
}

/// [`failed_snapshots_to_prune`] over any population of rows — the schedule's
/// own children, or (`snapshot_policy::manual_failed_snapshots_to_prune`) a
/// policy's failed manual runs. One selection rule, so the data-safety skips
/// below cannot drift between the two bounds. `folded_through` is the caller's
/// "already counted" guard (see [`failed_snapshots_to_prune`]); it filters the
/// over-the-bound rows only, never changes which rows the bound retains.
pub(crate) fn failed_rows_to_prune<'a>(
    snapshots: impl Iterator<Item = &'a Snapshot>,
    limit: u32,
    folded_through: impl Fn(&Snapshot) -> bool,
) -> Vec<String> {
    use kopiur_api::SnapshotPhase;
    let failed = snapshots.filter(|s| {
        let st = s.status.as_ref();
        // Exhaustive, not `== Failed`: this set's members get DELETED, so
        // every phase must say out loud whether it belongs in the
        // failure-history bound rather than inheriting an answer.
        let is_failed_history = st.and_then(|s| s.phase.as_ref()).is_some_and(|p| match p {
            SnapshotPhase::Failed => true,
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged => false,
            // Never delete a CR whose phase this build cannot read.
            SnapshotPhase::Unknown(_) => false,
        });
        is_failed_history
            && s.metadata.deletion_timestamp.is_none()
            // Never auto-delete a Failed snapshot that produced a kopia snapshot.
            && st.and_then(|s| s.snapshot.as_ref()).is_none()
    });
    let mut buckets: BTreeMap<String, Vec<&Snapshot>> = BTreeMap::new();
    for s in failed {
        let key = s
            .spec
            .repository
            .as_ref()
            .map(|r| repo_key(r, s.namespace().as_deref().unwrap_or_default()))
            .unwrap_or_default();
        buckets.entry(key).or_default().push(s);
    }
    buckets
        .into_values()
        .flat_map(|mut rows| {
            // Newest first; an unknown terminal time (`None`) sorts last
            // (treated as oldest) → pruned first.
            rows.sort_by_key(|s| std::cmp::Reverse(snapshot_terminal_time(s)));
            rows.into_iter()
                .skip(limit as usize)
                .filter(|s| folded_through(s))
                .filter_map(|s| s.metadata.name.clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Enforce `failedJobsHistoryLimit`: prune the schedule's oldest `Failed` Snapshots
/// beyond the limit. Consumes the shared per-reconcile children slice (#382 M1)
/// and the GFS-prune delete idiom (delete the CR → its finalizer +
/// `deletionPolicy` handle any kopia cleanup).
pub(super) async fn prune_failed_history(
    api: &Api<Snapshot>,
    schedule: &str,
    children: &[Snapshot],
    limit: Option<u32>,
    folded_through: impl Fn(&Snapshot) -> bool,
) -> Result<()> {
    let limit = kopiur_api::consts::effective_failed_jobs_history_limit(limit);
    for name in failed_snapshots_to_prune(children, limit, folded_through) {
        // #382 C2: `children` may be store-derived — trust the cache to SELECT,
        // verify live before DESTROYING. A row that vanished or started
        // terminating since the reflector snapshot is skipped.
        if !io::confirm_row_live(api, &name).await? {
            continue;
        }
        // Stamp `pruned-by: failed-history` THEN delete, so the finalizer treats
        // this as an operator prune (bypassing the mass-deletion breaker), never
        // an external deletion. `failed_snapshots_to_prune` already excludes
        // terminating CRs, so there is no stamp-only partition here.
        io::annotate_then_delete_snapshot(api, &name, PrunedBy::FailedHistory).await?;
        tracing::info!(schedule = %schedule, snapshot = %name, "pruned Failed Snapshot (failedJobsHistoryLimit)");
    }
    Ok(())
}

/// Propagate a `spec.deletion.onScheduleDelete` edit to this schedule's existing
/// produced `Snapshot` children (labelled `SCHEDULE_LABEL`) whose stamped value
/// has drifted from `desired` ([`children_needing_cascade_stamp`]). One targeted
/// merge-patch per child under the controller field manager. Consumes the shared
/// per-reconcile children slice (#382 M1). Best-effort exactly like
/// [`prune_failed_history`]: a per-child error is logged and the reconcile
/// continues — propagation must never block firing the due backup.
async fn propagate_cascade_stamp(
    api: &Api<Snapshot>,
    schedule: &str,
    children: &[Snapshot],
    desired: ScheduleDeletePolicy,
) -> Result<()> {
    let value = serde_json::to_value(desired).unwrap_or(serde_json::Value::Null);
    for name in children_needing_cascade_stamp(children, desired) {
        let patch = serde_json::json!({ "spec": { "onScheduleDelete": value } });
        match api
            .patch(
                &name,
                &PatchParams::apply(io::FIELD_MANAGER),
                &Patch::Merge(&patch),
            )
            .await
        {
            Ok(_) => {
                tracing::info!(schedule = %schedule, snapshot = %name, ?desired, "propagated onScheduleDelete to child")
            }
            Err(kube::Error::Api(ae)) if ae.code == 404 => {}
            Err(e) => {
                tracing::warn!(schedule = %schedule, snapshot = %name, error = %e, "propagating onScheduleDelete to child failed; continuing")
            }
        }
    }
    Ok(())
}

/// **Pure.** Names of a schedule's produced `Snapshot` children whose stamped
/// `spec.onScheduleDelete` must be re-stamped to `desired` (the schedule's
/// current effective cascade policy) after a `spec.deletion.onScheduleDelete`
/// edit. A child is selected iff it is NOT terminating AND its EFFECTIVE stamped
/// value differs from `desired`:
///
/// - stamped == `desired` → skip (already correct).
/// - stamped absent, `desired == Retain` → skip: an absent value already
///   resolves to `Retain` ([`effective_on_schedule_delete`]), so stamping it
///   would be pure status churn.
/// - stamped absent, `desired == Delete` → select: the child needs the explicit
///   `Delete` stamp so the cascade guard cascades.
/// - stamped differs (e.g. `Retain` vs. desired `Delete`) → select.
/// - terminating (deletionTimestamp set) → skip always: the child's finalizer is
///   already running on the value it captured; re-stamping it now is pointless
///   and races the delete.
pub fn children_needing_cascade_stamp(
    children: &[Snapshot],
    desired: ScheduleDeletePolicy,
) -> Vec<String> {
    children
        .iter()
        .filter(|c| c.metadata.deletion_timestamp.is_none())
        .filter(|c| {
            crate::snapshot::effective_on_schedule_delete(c.spec.on_schedule_delete) != desired
        })
        .filter_map(|c| c.metadata.name.clone())
        .collect()
}

/// The best-effort maintenance of this schedule's children population each
/// pass: the failed-history bound and the `onScheduleDelete` propagation. A
/// list error skips both (logged); neither may block firing the due backup.
pub(super) async fn maintain_children(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    snap_api: &Api<Snapshot>,
    sched_name: &str,
    children: &Result<Vec<Snapshot>>,
) {
    let items = match children {
        Ok(items) => items,
        Err(e) => {
            tracing::warn!(schedule = %sched_name, error = %e, "could not list Snapshots; skipped failed-history prune and onScheduleDelete this pass");
            return;
        }
    };
    bound_failed_history(ctx, schedule, snap_api, sched_name, items).await;
    propagate_on_schedule_delete(schedule, snap_api, sched_name, items).await;
}

/// Bound failure history: prune this schedule's oldest `Failed`
/// Snapshots beyond `failedJobsHistoryLimit` (GFS retention only
/// prunes successes), so a persistently-failing precondition or
/// backend can't accumulate `Failed` CRs without limit. Best-effort. Only
/// rows already folded into BOTH the schedule's RECORDED
/// `status.lastCompletedRun` AND their policy's recorded
/// `status.runOutcome` cell are eligible (#871 prune guard). The policies are
/// read only when the schedule half leaves a candidate, so a steady state
/// costs no extra read.
async fn bound_failed_history(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    snap_api: &Api<Snapshot>,
    sched_name: &str,
    items: &[Snapshot],
) {
    let recorded = schedule
        .status
        .as_ref()
        .and_then(|s| s.last_completed_run.as_ref());
    let schedule_guard = super::outcome::schedule_folded_through(recorded, sched_name);
    let limit = schedule.spec.failed_jobs_history_limit;
    let candidates: std::collections::BTreeSet<String> = failed_snapshots_to_prune(
        items,
        kopiur_api::consts::effective_failed_jobs_history_limit(limit),
        &schedule_guard,
    )
    .into_iter()
    .collect();
    if candidates.is_empty() {
        return;
    }
    let candidate_rows: Vec<&Snapshot> = items
        .iter()
        .filter(|s| {
            s.metadata
                .name
                .as_ref()
                .is_some_and(|n| candidates.contains(n))
        })
        .collect();
    let policies = super::policy_guard::candidate_policies(ctx, &candidate_rows).await;
    let policy_guard = super::policy_guard::policies_folded_through(
        &policies,
        items,
        kopiur_api::consts::effective_failed_jobs_history_limit(limit),
    );
    if let Err(e) = prune_failed_history(snap_api, sched_name, items, limit, |c| {
        schedule_guard(c) && policy_guard(c)
    })
    .await
    {
        tracing::warn!(schedule = %sched_name, error = %e, "failed-history prune errored; continuing to schedule");
    }
}

/// Propagate a `spec.deletion.onScheduleDelete` edit to existing
/// produced children whose stamped cascade value has drifted (so an
/// edit to Delete actually cascades already-created Snapshots, not
/// just future ones). Best-effort.
async fn propagate_on_schedule_delete(
    schedule: &SnapshotSchedule,
    snap_api: &Api<Snapshot>,
    sched_name: &str,
    items: &[Snapshot],
) {
    let desired_cascade = kopiur_api::snapshot_schedule::effective_on_schedule_delete(
        schedule.spec.deletion.as_ref(),
    );
    if let Err(e) = propagate_cascade_stamp(snap_api, sched_name, items, desired_cascade).await {
        tracing::warn!(schedule = %sched_name, error = %e, "onScheduleDelete propagation errored; continuing to schedule");
    }
}
