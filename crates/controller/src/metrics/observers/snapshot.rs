//! Per-`Snapshot` observable gauges (stats, last success, deletion breaker,
//! repository gating, mover-slot queueing) and the pure predicates/attribute
//! builders behind them.

use std::sync::Arc;

use kube::ResourceExt;
use opentelemetry::KeyValue;
use opentelemetry::metrics::Meter;

use kopiur_api::common::RepositoryRef;
use kopiur_api::{Snapshot, SnapshotPhase, SnapshotStats};

use crate::consts::{DELETION_HELD_CONDITION, SNAPSHOT_CLEANUP_FINALIZER};

use super::ResourceStores;

// Per-Snapshot logical size in bytes, only when recorded.
pub(super) fn register_snapshot_size(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_size_bytes")
        .with_description("Logical size in bytes of a Snapshot, from status.stats.sizeBytes.")
        .with_callback(move |o| {
            for s in snapshots.state() {
                if let Some(size) = s
                    .status
                    .as_ref()
                    .and_then(|st| st.stats.as_ref())
                    .and_then(|st| st.size_bytes)
                {
                    o.observe(size, &snapshot_stat_attrs(&s));
                }
            }
        })
        .build();
}

// Per-Snapshot file count, only when known (unknown != 0).
pub(super) fn register_snapshot_files(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_files")
        .with_description("File count of a Snapshot (new+modified+unchanged). Absent when unknown.")
        .with_callback(move |o| {
            for s in snapshots.state() {
                if let Some(files) = s
                    .status
                    .as_ref()
                    .and_then(|st| st.stats.as_ref())
                    .and_then(SnapshotStats::total_files)
                {
                    o.observe(files, &snapshot_stat_attrs(&s));
                }
            }
        })
        .build();
}

// Per-Snapshot duration in seconds, only when recorded.
pub(super) fn register_snapshot_duration(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_duration_seconds")
        .with_description("Duration in seconds of a Snapshot, from status.timing.durationSeconds.")
        .with_callback(move |o| {
            for s in snapshots.state() {
                if let Some(dur) = s
                    .status
                    .as_ref()
                    .and_then(|st| st.timing.as_ref())
                    .and_then(|t| t.duration_seconds)
                {
                    o.observe(dur, &snapshot_stat_attrs(&s));
                }
            }
        })
        .build();
}

// Per-Snapshot last-success timestamp: the MOVER-recorded status.timing.endTime
// (a semantic change from the old Utc::now()-at-reconcile stamp), emitted only
// for a Succeeded Snapshot. Feeds the Helm staleness alert.
pub(super) fn register_snapshot_last_success(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_last_success_timestamp_seconds")
        .with_description("Unix timestamp of a Succeeded Snapshot, from status.timing.endTime.")
        .with_callback(move |o| {
            for s in snapshots.state() {
                if let Some(ts) = snapshot_success_unix(&s) {
                    o.observe(ts, &snapshot_stat_attrs(&s));
                }
            }
        })
        .build();
}

// Mass-deletion breaker observability (M3 plumbing; M4 wires the
// enforcement itself). Deliberately cheap and store-only: counts any
// deleting Snapshot that still carries the cleanup finalizer, grouped
// by its `status.resolved.repository` pin (unpinned → the single
// "unknown"/"unknown" bucket, never a per-repo guess). This is
// COARSER than the breaker's own count — it does not exclude operator
// prunes and never re-runs `plan_deletion` (which needs the
// SnapshotSchedule store this callback doesn't have) — so it may read
// higher than the threshold-relevant count. These are observability
// gauges, not the enforcement path.
pub(super) fn register_deletions_pending_external(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_deletions_pending_external")
        .with_description(
            "Snapshots being deleted that still carry the cleanup finalizer, by \
             repo_kind and repo_name (\"unknown\" if unresolved). Includes operator \
             prunes, so it can read higher than the mass-deletion breaker's count.",
        )
        .with_callback(move |o| {
            for s in snapshots.state() {
                if !counts_toward_deletion_gauge(&s) {
                    continue;
                }
                o.observe(1, &repo_gauge_attrs(crate::snapshot::pinned_repository(&s)));
            }
        })
        .build();
}

pub(super) fn register_deletions_held(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_deletions_held")
        .with_description(
            "Snapshots held by the mass-deletion breaker (DeletionHeld=True), by \
             repo_kind and repo_name (\"unknown\" if unresolved).",
        )
        .with_callback(move |o| {
            for s in snapshots.state() {
                if !counts_toward_deletion_gauge(&s) || !deletion_held(&s) {
                    continue;
                }
                o.observe(1, &repo_gauge_attrs(crate::snapshot::pinned_repository(&s)));
            }
        })
        .build();
}

// Snapshots parked behind a not-Ready repository (M6, #345): the circuit
// breaker holds them Pending (Ready reason `RepositoryNotReady`) rather
// than refusing them, so this is the "deferred work" population that
// drains automatically once the repository recovers.
pub(super) fn register_snapshot_gated(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_gated")
        .with_description(
            "Pending Snapshots waiting for their repository to become Ready \
             (RepositoryNotReady), per namespace and policy.",
        )
        .with_callback(move |o| {
            for g in gated_snapshot_counts(&snapshots.state()) {
                let mut attrs = vec![KeyValue::new("namespace", g.namespace.clone())];
                if let Some(policy) = g.policy.as_ref() {
                    attrs.push(KeyValue::new("policy", policy.clone()));
                }
                o.observe(g.count, &attrs);
            }
        })
        .build();
}

// Snapshots parked behind a FULL repository mover-Job pool
// (`spec.concurrency.maxConcurrentJobs` / KOPIUR_MAX_CONCURRENT_JOBS):
// `RepositorySlotAvailable=False`. Sibling of `kopiur_snapshot_gated`,
// and deliberately a SEPARATE series: a not-Ready repository is a fault
// to investigate, a full pool is the cap doing its job. Conflating them
// would make a correctly-throttled fleet indistinguishable from a broken
// one on the same alert.
//
// Observable, so the series vanishes the moment the run is admitted or
// deleted — a sync gauge could only zero it, and a lingering
// `waiting_for_slot == 0` line per Snapshot ever queued is exactly the
// #172/#175 staleness this family was rewritten to avoid.
pub(super) fn register_snapshot_waiting_for_slot(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_waiting_for_slot")
        .with_description(
            "1 for each Snapshot waiting for a mover slot on its repository \
             (RepositorySlotAvailable=False), by repository_kind, repository, \
             namespace and name. `sum by (repository)` is the queue depth.",
        )
        .with_callback(move |o| {
            for s in snapshots.state() {
                if waiting_for_slot(&s) {
                    o.observe(1, &waiting_for_slot_attrs(&s));
                }
            }
        })
        .build();
}

/// Whether a `Snapshot` counts toward the deletion-observability gauges
/// (`kopiur_snapshot_deletions_pending_external`/`_held`): it is being deleted
/// and still carries the cleanup finalizer. Deliberately NOT the
/// mass-deletion breaker's own predicate, which additionally excludes
/// operator prunes and needs the owning `SnapshotSchedule` — see the gauges'
/// registration comment for why these diverge. Pure so the counting rule is
/// unit-tested off-OTel.
pub(in crate::metrics) fn counts_toward_deletion_gauge(backup: &Snapshot) -> bool {
    backup.metadata.deletion_timestamp.is_some()
        && backup
            .metadata
            .finalizers
            .as_ref()
            .is_some_and(|f| f.iter().any(|x| x == SNAPSHOT_CLEANUP_FINALIZER))
}

/// Whether a `Snapshot`'s deletion is currently HELD by the mass-deletion
/// breaker (`DeletionHeld=True`). Pure so it's unit-tested off-OTel.
pub(in crate::metrics) fn deletion_held(backup: &Snapshot) -> bool {
    backup.status.as_ref().is_some_and(|s| {
        s.conditions
            .iter()
            .any(|c| c.type_ == DELETION_HELD_CONDITION && c.status == "True")
    })
}

/// The pinned repository's `(kind, name)`, or the single conservative
/// `("unknown", "unknown")` bucket when unpinned. Shared by every per-repo
/// attribute builder; each keeps its own attribute KEY names, so the metric
/// labels do not change.
pub(in crate::metrics) fn pinned_repo_kind_name(
    pinned: Option<&RepositoryRef>,
) -> (&'static str, String) {
    match pinned {
        Some(r) => (r.kind.kind_str(), r.name.clone()),
        None => ("unknown", "unknown".to_string()),
    }
}

/// `repo_kind`/`repo_name` attributes for the deletion-observability gauges:
/// the pinned repository's kind/name, or the single conservative
/// "unknown"/"unknown" bucket when unpinned — never a per-repo guess, and
/// never every-repo double-counting. Pure so the label mapping is
/// unit-tested off-OTel.
pub(in crate::metrics) fn repo_gauge_attrs(pinned: Option<&RepositoryRef>) -> [KeyValue; 2] {
    let (kind, name) = pinned_repo_kind_name(pinned);
    [
        KeyValue::new("repo_kind", kind),
        KeyValue::new("repo_name", name),
    ]
}

/// Attributes for a per-Snapshot stat series: `namespace`, `name`, and `policy`
/// only when the Snapshot has a `policyRef` (omitted for discovered snapshots).
fn snapshot_stat_attrs(s: &Snapshot) -> Vec<KeyValue> {
    let mut attrs = vec![
        KeyValue::new("namespace", s.namespace().unwrap_or_default()),
        KeyValue::new("name", s.name_any()),
    ];
    if let Some(pr) = s.spec.policy_ref.as_ref() {
        attrs.push(KeyValue::new("policy", pr.name.clone()));
    }
    attrs
}

/// The mover-recorded success timestamp of a Snapshot: `status.timing.endTime` as
/// unix seconds, but only when `phase == Succeeded`. `None` otherwise.
pub(in crate::metrics) fn snapshot_success_unix(s: &Snapshot) -> Option<i64> {
    let status = s.status.as_ref()?;
    // `Unchanged` counts. It means the source WAS read and hashed and is
    // protected — by the previous snapshot rather than a new one. Gating on
    // `Succeeded` alone freezes this timestamp for any policy with
    // `ignoreIdenticalSnapshots` over static data, and `KopiurBackupStale`
    // then pages for the healthy case (#351).
    let counts_as_backup = status.phase.as_ref().is_some_and(|p| match p {
        SnapshotPhase::Succeeded | SnapshotPhase::Unchanged => true,
        SnapshotPhase::Pending
        | SnapshotPhase::Running
        | SnapshotPhase::Failed
        | SnapshotPhase::Deleting
        // A discovered row mirrors a snapshot the operator did not produce and
        // carries no run timing of its own.
        | SnapshotPhase::Discovered => false,
        // Never claim a fresh backup from a phase this build cannot interpret:
        // a wrongly-advanced liveness timestamp silences `KopiurBackupStale`.
        SnapshotPhase::Unknown(_) => false,
    });
    if !counts_as_backup {
        return None;
    }
    status
        .timing
        .as_ref()?
        .end_time
        .as_deref()
        .and_then(kopiur_api::common::rfc3339_unix_secs)
}

/// Per-(namespace, policy) count of gated Snapshots for `kopiur_snapshot_gated`;
/// `policy` is `None` (label omitted) for Snapshots without a `policyRef`.
#[derive(Debug, Clone, PartialEq)]
struct GatedSnapshots {
    namespace: String,
    policy: Option<String>,
    count: i64,
}

/// Whether a `Snapshot` is currently parked behind a not-Ready repository:
/// phase `Pending` (or unset — a just-created CR defaults to `Pending`) AND the
/// `Ready` condition carries reason `RepositoryNotReady`. Pure so the gating
/// predicate is unit-tested off-OTel.
pub(in crate::metrics) fn snapshot_gated(s: &Snapshot) -> bool {
    let parked = match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        // Unset defaults to `Pending` for a just-created CR.
        None | Some(SnapshotPhase::Pending) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged,
        ) => false,
        // A phase this build cannot interpret is not knowably "parked at
        // Pending"; do not inflate the gated gauge with it.
        Some(SnapshotPhase::Unknown(_)) => false,
    };
    if !parked {
        return false;
    }
    s.status.as_ref().is_some_and(|st| {
        st.conditions.iter().any(|c| {
            c.type_ == crate::consts::READY_CONDITION
                && c.reason == crate::consts::REPOSITORY_NOT_READY_REASON
        })
    })
}

/// Reduce a Snapshot set to the gated population per (namespace, policy). Pure;
/// output sorted for deterministic tests.
fn gated_snapshot_counts(snapshots: &[Arc<Snapshot>]) -> Vec<GatedSnapshots> {
    use std::collections::HashMap;
    let mut counts: HashMap<(String, Option<String>), i64> = HashMap::new();
    for s in snapshots {
        if !snapshot_gated(s) {
            continue;
        }
        let policy = s.spec.policy_ref.as_ref().map(|p| p.name.clone());
        *counts
            .entry((s.namespace().unwrap_or_default(), policy))
            .or_default() += 1;
    }
    let mut out: Vec<GatedSnapshots> = counts
        .into_iter()
        .map(|((namespace, policy), count)| GatedSnapshots {
            namespace,
            policy,
            count,
        })
        .collect();
    out.sort_by(|a, b| (&a.namespace, &a.policy).cmp(&(&b.namespace, &b.policy)));
    out
}

/// Whether a `Snapshot` is currently queued behind its repository's mover-Job
/// pool: `RepositorySlotAvailable=False`.
///
/// Keyed on the CONDITION alone, not on the phase. The condition is written and
/// cleared by exactly one place (the pool gate), whereas `Pending` is shared by
/// half a dozen unrelated waits — so a phase check here would silently count
/// runs held by preflight, staging or a not-Ready repository as pool queueing.
/// Pure so the counting rule is unit-tested off-OTel.
pub(in crate::metrics) fn waiting_for_slot(s: &Snapshot) -> bool {
    let Some(st) = s.status.as_ref() else {
        return false;
    };
    // A TERMINAL run is not queued, whatever its conditions say. This is a
    // bound, not a belt-and-braces check: if the Job-creation status patch fails
    // AFTER `apply_mover_objects` succeeded, the Snapshot keeps a stale
    // `RepositorySlotAvailable=False` and can never shed it — the next reconcile
    // finds the Job already exists and returns long before the pool gate, so the
    // heal never runs again. Without this the gauge would emit `1` for that run
    // forever, including well past `Succeeded`, contradicting its own "the
    // series drains to absence" contract and holding a queue-depth alert on.
    //
    // Uses `SnapshotPhase::is_terminal` rather than a local `matches!` so the
    // partition stays in ONE exhaustive place: a new phase must be classified
    // there (and `Unknown` deliberately counts as not-terminal, so a newer
    // operator's genuinely-queued run stays visible).
    if st.phase.as_ref().is_some_and(|p| p.is_terminal()) {
        return false;
    }
    st.conditions.iter().any(|c| {
        c.type_ == crate::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION && c.status == "False"
    })
}

/// Attributes for `kopiur_snapshot_waiting_for_slot`: the repository the run is
/// queued behind (from the park-time `status.resolved.repository` pin, or the
/// conservative "unknown" bucket) plus the Snapshot's own identity.
///
/// `name` is included even though the repository is what an operator alerts on:
/// this is a per-CR gauge (hence the SINGULAR metric name), and without the CR's
/// name every queued Snapshot in one namespace would emit the SAME attribute
/// set — an observable gauge keeps one point per attribute set, so the series
/// would read `1` whether one run or fifty were queued, and `sum by
/// (repository)` could never be the queue depth it is documented to be.
pub(in crate::metrics) fn waiting_for_slot_attrs(s: &Snapshot) -> Vec<KeyValue> {
    let pinned = s
        .status
        .as_ref()
        .and_then(|st| st.resolved.as_ref())
        .and_then(|r| r.repository.as_ref());
    let (kind, repository) = pinned_repo_kind_name(pinned);
    vec![
        KeyValue::new("repository_kind", kind),
        KeyValue::new("repository", repository),
        KeyValue::new("namespace", s.namespace().unwrap_or_default()),
        KeyValue::new("name", s.name_any()),
    ]
}
