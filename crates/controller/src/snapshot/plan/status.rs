//! The `Snapshot`'s status projection: the `Ready` outcome and condition, the
//! staged-source conditions, the park status, and the existing-conditions read.

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryRef;
use kopiur_api::snapshot::SnapshotPhase;
use kube::Resource;

use crate::io;

/// Map a `Snapshot` phase to its kstatus [`io::ReadyOutcome`] (ADR-0005 §2), so
/// `kubectl wait --for=condition=Ready` and Flux/Argo health work uniformly. Pure +
/// exhaustive: a new phase cannot compile until its Ready mapping is decided.
///
/// - `Succeeded`/`Discovered`/`Unchanged` → `Ready`. `Unchanged` is Ready for the
///   same reason the others are: the source IS protected. It is covered by the
///   previous snapshot rather than one of its own, which is a fact about which
///   manifest holds the bytes, not about whether the backup worked. Reporting it
///   as anything else would make `kubectl wait --for=condition=Ready` and every
///   Flux/Argo health check fail on a healthy dedupe.
/// - `Failed` → `Stalled` (terminal: won't progress without a spec change/retry).
/// - `Pending`/`Running`/`Deleting` → `Reconciling` (in flight).
pub fn snapshot_ready_outcome(phase: &SnapshotPhase) -> io::ReadyOutcome {
    match phase {
        SnapshotPhase::Succeeded | SnapshotPhase::Discovered | SnapshotPhase::Unchanged => {
            io::ReadyOutcome::Ready
        }
        SnapshotPhase::Failed => io::ReadyOutcome::Stalled,
        SnapshotPhase::Pending | SnapshotPhase::Running | SnapshotPhase::Deleting => {
            io::ReadyOutcome::Reconciling
        }
        // Never `Ready` (a health check must not pass on a phase we cannot read)
        // and never `Stalled` (it may well be progressing under a newer
        // operator): `Reconciling` keeps `kubectl wait` honest.
        SnapshotPhase::Unknown(_) => io::ReadyOutcome::Reconciling,
    }
}

/// Build the `(phase, observedGeneration, conditions)` status JSON for a `Snapshot`
/// reaching `phase`, deriving the kstatus Ready/Reconciling/Stalled conditions via
/// [`snapshot_ready_outcome`] + [`io::set_ready`]. Existing conditions (e.g.
/// `CredentialsAvailable`) are preserved by `set_ready`'s upsert.
pub(in crate::snapshot) fn snapshot_ready_status(
    backup: &Snapshot,
    phase: SnapshotPhase,
    reason: &str,
    message: &str,
) -> serde_json::Value {
    snapshot_ready_status_over(
        backup,
        &phase,
        reason,
        message,
        &existing_conditions(backup),
    )
}

/// Like [`snapshot_ready_status`], but additionally upserts a domain condition
/// (e.g. `SourceStaged=False`) into the same write, so a terminal transition
/// carries both the specific condition and the derived kstatus set atomically.
pub(in crate::snapshot) fn snapshot_ready_status_with_condition(
    backup: &Snapshot,
    phase: SnapshotPhase,
    reason: &str,
    message: &str,
    condition_type: &str,
    condition_status: bool,
) -> serde_json::Value {
    snapshot_ready_status_with_condition_on(
        backup,
        &existing_conditions(backup),
        phase,
        reason,
        message,
        condition_type,
        condition_status,
    )
}

/// [`snapshot_ready_status_with_condition`] over an EXPLICIT conditions base — for a writer
/// that is NOT the first of its reconcile and so must seed from the LIVE array
/// ([`io::live_conditions`]) rather than `backup.status`. Mirrors
/// `restore::plan::restore_ready_status_on`, which exists for the same reason.
///
/// `backup` still supplies the generations: `observedGeneration` must name the spec THIS pass
/// reconciled, which a live re-read can have already moved past.
pub(in crate::snapshot) fn snapshot_ready_status_with_condition_on(
    backup: &Snapshot,
    base: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    phase: SnapshotPhase,
    reason: &str,
    message: &str,
    condition_type: &str,
    condition_status: bool,
) -> serde_json::Value {
    let seeded = io::upsert_condition(
        base,
        condition_type,
        condition_status,
        reason,
        message,
        backup.meta().generation,
    );
    snapshot_ready_status_over(backup, &phase, reason, message, &seeded)
}

/// The `SourceStaged` conditions array for one staging pass — the single place BOTH staging
/// writers (`StagingOutcome::Ready` and `StagingOutcome::Waiting`) build their array, so the
/// property that actually matters is unit-testable without a cluster.
///
/// `existing` MUST be the LIVE array ([`io::live_conditions`]), never
/// `backup.status.conditions`. Staging runs LATE in the launch pass — after the
/// `CredentialsAvailable` clear and after the #464 inherit heal — and a `conditions` merge
/// patch REPLACES the array, so seeding it from the reconcile-START copy resurrects whatever
/// those earlier writers had just cleared. That is not self-correcting: the next pass reads
/// the resurrected value, heals it, and clobbers it again from its own start-of-pass copy,
/// forever. Pinned by `the_inherit_heal_survives_the_rest_of_the_launch_pass`.
///
/// `generation` stays the OBSERVED generation (`backup.meta().generation`), not the live
/// object's: the condition records the spec this pass reconciled.
pub(in crate::snapshot) fn staged_conditions(
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    met: bool,
    reason: &str,
    message: &str,
    generation: Option<i64>,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    io::upsert_condition(
        existing,
        crate::consts::SOURCE_STAGED_CONDITION,
        met,
        reason,
        message,
        generation,
    )
}

/// The status body written when the repository-pool gate PARKS a run: phase
/// `Pending`, `RepositorySlotAvailable=False`/`WaitingForSlot` with `message`,
/// the derived kstatus set — and `status.resolved.repository`, pinned HERE
/// rather than at Job creation.
///
/// **Why stamp `resolved.repository` at park time.** Everything that observes a
/// queued run keys off it: the `kopiur_snapshot_waiting_for_slot` gauge labels
/// its series from it, and it is the only place a `kubectl get -o yaml` of a
/// parked Snapshot says WHICH repository it is queued behind. The ordinary stamp
/// happens in the Job-creation patch, which a parked run by definition never
/// reaches — so without this, a queued backup would be observable only as an
/// unattributed `Pending`.
///
/// **Byte-stability.** The `resolved` key is included ONLY when the pinned ref
/// differs from what status already carries. `io::patch_status_if_changed`
/// compares the keys present in the desired body, and a run that previously
/// stamped the FULL `resolved` block (repository + sources + credentialProjection)
/// would never compare equal to a repository-only body — so unconditionally
/// including it would make every parked pass a real write, bumping
/// `resourceVersion`, re-triggering the primary watch and hot-looping the
/// reconciler for as long as the queue lasts.
pub(in crate::snapshot) fn park_status(
    backup: &Snapshot,
    message: &str,
    pinned: &RepositoryRef,
) -> serde_json::Value {
    let mut status = snapshot_ready_status_with_condition(
        backup,
        SnapshotPhase::Pending,
        crate::consts::WAITING_FOR_SLOT_REASON,
        message,
        crate::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION,
        false,
    );
    let already = backup
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.as_ref());
    if already != Some(pinned)
        && let Some(obj) = status.as_object_mut()
    {
        obj.insert(
            "resolved".to_string(),
            serde_json::json!({ "repository": pinned }),
        );
    }
    status
}

pub(in crate::snapshot) fn existing_conditions(
    backup: &Snapshot,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    backup
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default()
}

fn snapshot_ready_status_over(
    backup: &Snapshot,
    phase: &SnapshotPhase,
    reason: &str,
    message: &str,
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> serde_json::Value {
    use kopiur_api::common::PhaseLabel;
    let generation = backup.meta().generation;
    let conditions = io::set_ready(
        existing,
        generation,
        snapshot_ready_outcome(phase),
        reason,
        message,
    );
    serde_json::json!({
        "phase": phase.label(),
        "observedGeneration": generation,
        "conditions": conditions,
    })
}
