//! **Pure** retention decisions over a policy's `Snapshot` children: the GFS
//! delete set, the `Unchanged` / failed-manual history bounds, the
//! single→multi spec-pin backfill, the ready-subset execution filter, the
//! terminating-row partition, and the derived failure streak / last success.
//! Executed by `super::prune`.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::Snapshot;
use kopiur_api::common::Retention;
use kopiur_api::retention::select_kept;

use super::{retention_group_key, retention_view};
use crate::snapshot_schedule::snapshot_terminal_time;
#[cfg(doc)]
use kopiur_api::Origin;

/// Decide which `Snapshot` CR names to delete under a GFS `policy`. Wraps
/// `api::retention::select_kept`; returns the `delete` set. Snapshots that are not
/// terminal-successful are ignored entirely (never selected for deletion here).
/// `policy_is_multi` is [`kopiur_api::is_multi_repo`] over the CURRENT spec —
/// see [`retention_group_key`] for how it shapes the buckets.
pub fn backups_to_delete(
    backups: &[Snapshot],
    policy: &Retention,
    policy_is_multi: bool,
) -> Vec<String> {
    // GFS is applied PER SOURCE, not per policy. `select_kept` has no grouping
    // key, so feeding one policy's whole child set through it once would make a
    // 7-PVC `pvcSelector` fan-out under `keepDaily: 7` keep SEVEN SNAPSHOTS
    // TOTAL — one day across all seven volumes — instead of seven days each.
    // That is silent data loss introduced by the fan-out, so the grouping is
    // not optional (#346).
    //
    // Un-fanned Snapshots all share the empty key, so a single-source policy is
    // exactly one bucket and behaves byte-for-byte as before.
    //
    // The population and the bucketing (including the #382 C1 exclusion of
    // terminating rows) are `kopiur_api::retention::retention_buckets`, shared
    // with the web UI's retention preview so the two cannot evaluate different
    // sets. Only the "which side of the line" decision is here.
    let refs: Vec<&Snapshot> = backups.iter().collect();
    kopiur_api::retention::retention_buckets(&refs, policy_is_multi)
        .values()
        .flat_map(|views| select_kept(views, policy).delete)
        .collect()
}

/// **Pure.** The `Unchanged` Snapshots to prune: everything past the newest
/// `limit`, newest first.
///
/// These rows are bounded by NOTHING else. GFS retention skips them —
/// [`retention_view`] requires `Succeeded` *and* a recorded `status.snapshot`,
/// and an `Unchanged` run has neither, which is correct: a restore point that
/// does not exist must never displace one that does. But
/// `failedJobsHistoryLimit` only counts `Failed`, so without this an hourly
/// schedule over a static PVC accrues 24 `Unchanged` CRs a day, forever (#351).
///
/// They carry no kopia manifest, so deleting one reclaims nothing and risks
/// nothing; their only value is the observability of "the schedule ran and
/// found nothing to do". Bounded by the flat `failedJobsHistoryLimit` default
/// rather than a new knob, and applied here — over the policy's `CONFIG_LABEL`
/// children — so manual `kubectl kopiur snapshot now` runs are bounded too, not
/// just scheduled ones.
pub fn unchanged_snapshots_to_prune(
    backups: &[Snapshot],
    limit: u32,
    policy_is_multi: bool,
) -> Vec<String> {
    use kopiur_api::SnapshotPhase;
    // Bucketed by source (and, for a multi-repo policy, the repository pin),
    // exactly like `backups_to_delete` above and for the same reason: a flat
    // bound over a 20-PVC fan-out would keep 10 rows TOTAL, so most volumes
    // would retain no record that the schedule ran at all, and every pass
    // would churn ~10 finalizer-guarded deletes.
    let mut buckets: BTreeMap<String, Vec<&Snapshot>> = BTreeMap::new();
    for s in backups.iter().filter(|s| {
        s.status.as_ref().and_then(|st| st.phase.as_ref()) == Some(&SnapshotPhase::Unchanged)
            && s.metadata.deletion_timestamp.is_none()
    }) {
        buckets
            .entry(retention_group_key(s, policy_is_multi))
            .or_default()
            .push(s);
    }
    buckets
        .into_values()
        .flat_map(|mut rows| {
            // Newest first; an unknown terminal time sorts last (oldest) →
            // pruned first.
            rows.sort_by_key(|s| std::cmp::Reverse(snapshot_terminal_time(s)));
            rows.into_iter()
                .skip(limit as usize)
                .filter_map(|s| s.metadata.name.clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// **Pure.** The failed MANUAL Snapshots to prune: everything past the newest
/// `limit` per repository, by the exact rule a schedule applies to its own
/// failures ([`crate::snapshot_schedule::failed_rows_to_prune`] — artifact-
/// owning and terminating rows are never selected).
///
/// A schedule bounds the failures it fires (`failedJobsHistoryLimit`), but a
/// manual run (`kubectl kopiur snapshot now`, a GitOps-applied `Snapshot`)
/// carries no schedule label, so no schedule ever counted it: failed manual
/// runs accumulated without bound, against the locked "failures are bounded by
/// a flat `failedJobsHistoryLimit`" contract (#695). Bounded here, over the
/// policy's `CONFIG_LABEL` children, by the flat default — exactly how the
/// `Unchanged` rows above are bounded for the same reason.
///
/// Only rows whose origin is `Manual` AND that carry no schedule label are
/// this bound's business. Scheduled rows belong to their schedule's own
/// (configurable) limit; discovered/adopted/replicated rows are catalog history
/// and never `Failed` runs of this policy. Exhaustive over [`Origin`] so a new
/// origin must say which bound owns it.
///
/// **Fold guard (#871):** a row past the bound is only pruned once
/// `folded_through` says its outcome is recorded — the reconciler passes
/// `run_outcome::policy_cells_folded_through` over the RECORDED
/// `status.runOutcome`, so a counted failure is never erased before its cell
/// has counted it.
pub fn manual_failed_snapshots_to_prune(
    backups: &[Snapshot],
    limit: u32,
    folded_through: impl Fn(&Snapshot) -> bool,
) -> Vec<String> {
    let manual = backups.iter().filter(|s| {
        let manual_origin = match crate::snapshot::resolve_origin(s) {
            Some(kopiur_api::Origin::Manual) => true,
            Some(
                kopiur_api::Origin::Scheduled
                | kopiur_api::Origin::Discovered
                | kopiur_api::Origin::Adopted
                | kopiur_api::Origin::Replicated,
            )
            | None => false,
        };
        manual_origin && !s.labels().contains_key(kopiur_api::consts::SCHEDULE_LABEL)
    });
    crate::snapshot_schedule::failed_rows_to_prune(manual, limit, folded_through)
}

/// Upper bound on spec-pin backfill patches issued per reconcile pass — keeps
/// a thousand-child policy's single→multi edit from turning one reconcile into
/// a thousand-write burst; the steady requeue drains the rest.
const PIN_BACKFILL_BATCH: usize = 50;

/// **Pure.** The single→multi edit backfill decision (#368): which existing
/// produced children of a NOW-multi-repo policy should get `spec.repository`
/// patched on, and with what. Rows in → `(name, spec merge-patch body)` out;
/// the reconciler executes them (bounded by [`PIN_BACKFILL_BATCH`]).
///
/// A row is selected iff it has a `policyRef` (produced/adopted — discovered
/// rows have no recipe), NO `spec.repository` pin yet, IS NOT terminating, and
/// its `status.resolved.repository` names the repository it actually ran
/// against — that run-time pin is controller-written truth, so promoting it to
/// the spec pin is a record of fact, not a guess. Rows with NEITHER pin stay
/// unpinned (the ""-repo retention bucket) and age out — their repository is
/// genuinely unknowable and is never invented. Idempotent: once patched, the
/// spec pin exists and the row is never selected again.
///
/// The patch body is a JSON merge over `spec` carrying only `repository`
/// (already normalized — the run-time pin is written normalized), applied via
/// SSA under a dedicated field manager so this backfill owns exactly that one
/// field and can never shed or clobber the minting manager's other spec fields.
pub fn repository_pin_backfill_patches(backups: &[Snapshot]) -> Vec<(String, serde_json::Value)> {
    backups
        .iter()
        .filter(|b| {
            b.spec.policy_ref.is_some()
                && b.spec.repository.is_none()
                && b.metadata.deletion_timestamp.is_none()
        })
        .filter_map(|b| {
            let pinned = b.status.as_ref()?.resolved.as_ref()?.repository.as_ref()?;
            Some((
                b.metadata.name.clone()?,
                serde_json::json!({ "spec": { "repository": pinned } }),
            ))
        })
        .take(PIN_BACKFILL_BATCH)
        .collect()
}

/// **Pure.** Restrict a prune-execution set to rows the reconciler can act on
/// while part of a multi-repo policy's fleet is down (#368 M10).
///
/// `all_ready` short-circuits to the full set — which is every single-repo
/// pass that reaches pruning at all (a not-ready single repo parks earlier),
/// so the classic shape is byte-identical. With a not-ready subset, only rows
/// whose mint-time pin (`spec.repository`) names a READY repository execute: a
/// delete fires the Snapshot finalizer, which contacts the row's repository —
/// against a down repo that just parks the row in `Deleting`. Unpinned rows
/// (pre-fan-out history whose repository is not knowable from the spec) are
/// deferred too, conservatively. Deferred rows are simply re-selected by the
/// next pass once their repository recovers — GFS selection is deterministic.
pub(super) fn executable_prunes(
    selected: Vec<String>,
    backups: &[Snapshot],
    ready_keys: &std::collections::BTreeSet<String>,
    all_ready: bool,
) -> Vec<String> {
    if all_ready {
        return selected;
    }
    use std::collections::HashMap;
    let by_name: HashMap<&str, &Snapshot> = backups
        .iter()
        .filter_map(|b| b.metadata.name.as_deref().map(|n| (n, b)))
        .collect();
    selected
        .into_iter()
        .filter(|name| {
            by_name.get(name.as_str()).is_some_and(|b| {
                b.spec.repository.as_ref().is_some_and(|pin| {
                    let ns = b.namespace().unwrap_or_default();
                    ready_keys.contains(&kopiur_api::common::repo_key(pin, &ns))
                })
            })
        })
        .collect()
}

/// **Pure.** Split the GFS-`selected` deletion set against the LIVE objects into
/// `(to_delete, to_stamp_only)`:
///
/// - `to_delete`: selected AND NOT terminating — the normal prune: stamp
///   `pruned-by: retention` then delete.
/// - `to_stamp_only`: selected AND terminating AND MISSING a valid `pruned-by`
///   annotation — an old-operator prune wave that was `kubectl delete`d before
///   this code stamped a discriminator. Stamp the annotation ONLY (no delete —
///   it is already terminating) so its finalizer reclassifies as a prune and
///   DRAINS without a human ack, instead of being held as an external deletion.
/// - A selected + terminating CR that ALREADY carries a valid `pruned-by` is in
///   NEITHER set (nothing to do — it is already draining correctly).
///
/// A selected name absent from `backups` (already gone) is skipped.
pub fn partition_retention_prune(
    backups: &[Snapshot],
    selected: &[String],
) -> (Vec<String>, Vec<String>) {
    use std::collections::HashMap;
    let by_name: HashMap<&str, &Snapshot> = backups
        .iter()
        .filter_map(|b| b.metadata.name.as_deref().map(|n| (n, b)))
        .collect();
    let mut to_delete = Vec::new();
    let mut to_stamp_only = Vec::new();
    for name in selected {
        let Some(b) = by_name.get(name.as_str()) else {
            continue;
        };
        if b.metadata.deletion_timestamp.is_none() {
            to_delete.push(name.clone());
        } else if crate::snapshot::pruned_by(b.annotations()).is_none() {
            to_stamp_only.push(name.clone());
        }
    }
    (to_delete, to_stamp_only)
}

/// Count the most-recent run of consecutive `Failed` backups before the latest
/// `Succeeded` one (the store-backed `kopiur_snapshot_consecutive_failures`
/// gauge, derived per policy from the Snapshot store in
/// `crate::metrics::Metrics::register_resource_observers`). Only terminal
/// backups (Succeeded/Failed) count; ordering is by `endTime` (falling back to
/// the CR creation time). Pure. ADR §4.13.
pub fn consecutive_failures<'a>(backups: impl IntoIterator<Item = &'a Snapshot>) -> i64 {
    use kopiur_api::SnapshotPhase;
    let terminal_time = |b: &Snapshot| -> Option<(DateTime<Utc>, SnapshotPhase)> {
        let status = b.status.as_ref()?;
        let phase = status.phase.clone()?;
        // Exhaustive, NOT `SnapshotPhase::is_terminal()`: a streak is about RUNS,
        // so `Discovered` (terminal, but never a run of this policy) is
        // deliberately excluded — the sets differ.
        let counts_toward_streak = match phase {
            SnapshotPhase::Succeeded | SnapshotPhase::Failed | SnapshotPhase::Unchanged => true,
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered => false,
            // A phase this build cannot read is neither a success nor a
            // failure; keeping it out leaves the streak on known evidence only.
            SnapshotPhase::Unknown(_) => false,
        };
        if !counts_toward_streak {
            return None;
        }
        let t = snapshot_terminal_time(b)?;
        Some((t, phase))
    };
    let mut terminal: Vec<(DateTime<Utc>, SnapshotPhase)> =
        backups.into_iter().filter_map(terminal_time).collect();
    // Newest first.
    terminal.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let mut n = 0;
    for (_, phase) in terminal {
        match phase {
            SnapshotPhase::Failed => n += 1,
            // `Unchanged` breaks the streak exactly like `Succeeded`: a run that
            // read the source and found it identical is proof the backup path
            // works. Letting it fall through to a `_ => {}` wildcard would leave
            // the streak frozen at its last value, so `KopiurBackupFailing`
            // could never clear for a policy that recovered and then went quiet.
            SnapshotPhase::Succeeded | SnapshotPhase::Unchanged => break,
            // Unreachable: `terminal_time` already filtered these out. Named
            // rather than `_ =>` so the filter and this match must be updated
            // together when a phase is added.
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unknown(_) => {}
        }
    }
    n
}

/// Pure: the max `status.timing.endTime` over `Succeeded` Snapshots, as RFC3339
/// (backs `status.lastSuccessfulSnapshot`, §3). Fed the per-reconcile `backups`
/// slice — unit-tested without a cluster.
pub fn latest_successful_end_time(backups: &[Snapshot]) -> Option<String> {
    backups
        .iter()
        .filter_map(retention_view)
        .map(|v| v.end_time)
        .max()
        .map(|t| t.to_rfc3339())
}
