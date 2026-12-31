//! Which `Snapshot` CRs are PENDING members of a repository's batch: the
//! candidate scan, the per-row member projection, and the breaker / newest-pending
//! reads over them.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use kopiur_api::Snapshot;
use kopiur_api::common::NamespaceDeletePolicy;
use kopiur_mover::workspec::SnapshotAnchor;
use kube::{Resource, ResourceExt};

use crate::snapshot::plan::{
    BreakerState, DeletionFacts, DeletionPlan, OwnerState, breaker_relevant,
    effective_deletion_policy, effective_on_schedule_delete, pinned_repository, plan_deletion,
    pruned_by, resolve_origin, schedule_owner_ref,
};

use super::claims::note_other_owners;
use super::pinned_repo_key;

/// One member of a pending batch delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMember {
    /// The `Snapshot` CR's namespace.
    pub namespace: String,
    /// The `Snapshot` CR's name.
    pub name: String,
    /// The `Snapshot` CR's uid — the no-overlap invariant's identity key.
    pub uid: String,
    /// The kopia manifest id to delete.
    pub snapshot_id: String,
    /// Stale-id self-heal anchor (mirrors `SnapshotDeleteOp::anchor`).
    pub anchor: SnapshotAnchor,
    /// Ids other `Snapshot`s record for the same snapshot, which the self-heal
    /// must leave alone ([`note_other_owners`]).
    pub owned_elsewhere: Vec<String>,
    /// Breaker-RELEVANT ([`crate::snapshot::plan::breaker_relevant`]): this member is a
    /// destructive external delete that counts toward / can be held by the
    /// mass-deletion breaker, NOT an exempt operator prune. Unstamped and
    /// `policy-cascade` (which only reaches the counting set as a destructive
    /// delete under an `onNamespaceDelete: Delete` teardown) are external;
    /// `retention`/`failed-history` prunes are not. All ride the same batch Job
    /// (dispatch is identical); this flag lets the count/held-set/ack-value logic
    /// tell them apart without re-deriving pruned-by, and shares its exhaustive
    /// classification with [`crate::snapshot::plan::counts_toward_breaker`] so they never
    /// disagree on which stamps are exempt.
    pub external: bool,
    /// The CR's `metadata.deletionTimestamp`, converted to `chrono`.
    pub deletion_timestamp: chrono::DateTime<chrono::Utc>,
    /// Whether the CR carries a `status.resolved.repository` pin (pre-#255 CRs
    /// have none). The COUNTING set treats a pin-less CR as matching EVERY key
    /// (over-count is fail-safe; see [`repo_matches`]); the FIRE set uses this
    /// to enroll a pin-less PEER into NO repository's batch — only its own
    /// self-fire, whose live repo resolution is authoritative, drains it
    /// ([`fire_eligible`](super::fire_eligible), IMPORTANT-4).
    pub pinned: bool,
    /// Whether the CR carries a `SnapshotSchedule` controller ownerRef
    /// ([`schedule_owner_ref`]). The FIRE set drops a schedule-OWNED peer while
    /// the schedule reflector store is unsynced (its owner state defaults to
    /// `Alive`, turning the cascade guard off — a cascade-retain child would
    /// look fireable); it stays in the COUNTING set regardless
    /// ([`fire_eligible`](super::fire_eligible), IMPORTANT-3a).
    pub schedule_owned: bool,
}

/// The `Snapshot`'s `metadata.deletionTimestamp`, converted from the
/// k8s-openapi `Time` (a jiff `Timestamp`) to `chrono`. `None` if unset or
/// unrepresentable.
fn deletion_timestamp_utc(backup: &Snapshot) -> Option<chrono::DateTime<chrono::Utc>> {
    let t = backup.meta().deletion_timestamp.as_ref()?;
    chrono::DateTime::from_timestamp(t.0.as_second(), 0)
}

/// The `SnapshotAnchor` self-heal identity for a `Snapshot`, built from its
/// pinned `status.snapshot`/`status.timing` (the same source fields
/// [`crate::snapshot::build::snapshot_anchor`] reads).
fn anchor_for(backup: &Snapshot) -> SnapshotAnchor {
    let snap = backup.status.as_ref().and_then(|s| s.snapshot.as_ref());
    let timing = backup.status.as_ref().and_then(|s| s.timing.as_ref());
    SnapshotAnchor {
        source_path: snap
            .and_then(|s| s.identity.source_path.clone())
            .unwrap_or_default(),
        start_time: timing.and_then(|t| t.start_time.clone()),
        username: snap.map(|s| s.identity.username.clone()),
        hostname: snap.map(|s| s.identity.hostname.clone()),
    }
}

/// REPO MATCH RULE, in fixed precedence order: a CR whose
/// `status.resolved.repository` pin matches `key` matches; with no status pin,
/// the mint-time `spec.repository` pin (a multi-repo fan-out child or a
/// `SnapshotReplication` copy CR — stamped at CREATE, so present even before
/// any status lands) decides; a CR with NEITHER pin (pre-#255 / legacy
/// single-repo) matches EVERY key. Conservative: an unpinned CR is
/// over-counted into every repository's batch consideration rather than
/// silently excluded from all of them — over-count is the fail-safe direction
/// here (a missed member never gets deleted at all, while an extra candidate
/// is still gated by the plan-would-delete check). The spec-pin fallback
/// closes the unpinned WINDOW a copy CR would otherwise have between CREATE
/// and its status patch, during which it would match (and count toward) every
/// repository's breaker.
pub(super) fn repo_matches(backup: &Snapshot, key: &str) -> bool {
    if let Some(pinned) = backup
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
    {
        return pinned_repo_key(pinned) == key;
    }
    match backup.spec.repository.as_ref() {
        Some(pinned) => pinned_repo_key(pinned) == key,
        None => true,
    }
}

/// Distinct namespaces of the pending delete CANDIDATES for `key` — every CR
/// with a `deletionTimestamp`, our finalizer, a matching repo pin, and a recorded
/// snapshot id, BEFORE the plan filter. The caller resolves terminating-namespace
/// state over these and feeds it to [`pending_members`], so each member's plan is
/// evaluated in its real `(ns_terminating, ns_policy)` form. This is a SUPERSET of
/// the final member namespaces (a retain-cascade member whose plan flips to a
/// destructive external delete under `onNamespaceDelete: Delete` is dropped by the
/// `ns_terminating: false` plan check but its namespace is retained here), so no
/// would-flip member's namespace is missed. A candidate must have a
/// `deletionTimestamp` — so this is bounded by the CRs actually being deleted, not
/// the whole store.
pub fn pending_candidate_namespaces(snapshots: &[Arc<Snapshot>], key: &str) -> BTreeSet<String> {
    snapshots
        .iter()
        .filter(|s| is_pending_candidate(s, key))
        .filter_map(|s| s.namespace())
        .collect()
}

/// The candidate gate shared by [`pending_candidate_namespaces`] and
/// [`pending_member_for`]: pending (`deletionTimestamp`), our finalizer present,
/// repo pin matches `key`, and a recorded kopia snapshot id. Everything but the
/// plan classification (which is what the namespace-terminating state feeds).
fn is_pending_candidate(backup: &Snapshot, key: &str) -> bool {
    deletion_timestamp_utc(backup).is_some()
        && backup
            .finalizers()
            .iter()
            .any(|f| f == crate::consts::SNAPSHOT_CLEANUP_FINALIZER)
        && repo_matches(backup, key)
        && backup
            .status
            .as_ref()
            .and_then(|s| s.snapshot.as_ref())
            .is_some()
}

/// Filter a Store snapshot list to the pending destructive set for `key`:
/// `deletionTimestamp` set + our finalizer still present + plan-would-be
/// `DeleteSnapshot` (re-run [`plan_deletion`] with `breaker = Allowed`; this
/// excludes skip-annotated, Retain/Orphan, and cascade-retained via owner
/// state — but NOT an operator prune, whose own plan is also `DeleteSnapshot`
/// for policy `Delete`; see [`PendingMember::external`]) +
/// `status.snapshot.kopiaSnapshotID` present + repo match (see
/// [`repo_matches`]). `owner_lookup` supplies the owner state for each
/// candidate (the caller's schedule Store lookup).
///
/// Each member's plan is evaluated in its REAL `(ns_terminating, ns_policy)`
/// form: `terminating` is the set of member namespaces observed terminating
/// (resolved by the caller over [`pending_candidate_namespaces`]), and `ns_policy`
/// is the repository's `onNamespaceDelete`. This is what makes a retain-cascade
/// member (a `policy-cascade` stamp, or a schedule-cascade Retain) that flips to a
/// destructive external delete under an `onNamespaceDelete: Delete` namespace
/// teardown COUNT toward the breaker and become fireable — exactly like an
/// unstamped external child. A non-terminating member's plan ignores `ns_policy`,
/// so it is classified identically to the old `ns_terminating: false` form.
///
/// Each member also learns which ids other `Snapshot`s record for its snapshot
/// ([`note_other_owners`]).
pub fn pending_members(
    snapshots: &[Arc<Snapshot>],
    key: &str,
    owner_lookup: impl Fn(&Snapshot) -> OwnerState,
    terminating: &HashSet<String>,
    ns_policy: NamespaceDeletePolicy,
) -> Vec<PendingMember> {
    let mut members: Vec<PendingMember> = snapshots
        .iter()
        .filter_map(|s| pending_member_for(s, key, &owner_lookup, terminating, ns_policy))
        .collect();
    note_other_owners(&mut members, snapshots, key);
    members
}

fn pending_member_for(
    backup: &Snapshot,
    key: &str,
    owner_lookup: &impl Fn(&Snapshot) -> OwnerState,
    terminating: &HashSet<String>,
    ns_policy: NamespaceDeletePolicy,
) -> Option<PendingMember> {
    let deletion_timestamp = deletion_timestamp_utc(backup)?;
    if !backup
        .finalizers()
        .iter()
        .any(|f| f == crate::consts::SNAPSHOT_CLEANUP_FINALIZER)
    {
        return None;
    }
    if !repo_matches(backup, key) {
        return None;
    }
    let snapshot_id = backup
        .status
        .as_ref()?
        .snapshot
        .as_ref()?
        .kopia_snapshot_id
        .clone();
    let namespace = backup.namespace()?;

    let facts = DeletionFacts {
        policy: effective_deletion_policy(backup.spec.deletion_policy, resolve_origin(backup)),
        annotations: backup.annotations(),
        owner: owner_lookup(backup),
        cascade: effective_on_schedule_delete(backup.spec.on_schedule_delete),
        ns_terminating: terminating.contains(&namespace),
        ns_policy: Some(ns_policy),
        breaker: BreakerState::Allowed,
    };
    if !matches!(plan_deletion(facts), DeletionPlan::DeleteSnapshot) {
        return None;
    }

    Some(PendingMember {
        namespace,
        name: backup.name_any(),
        uid: backup.uid()?,
        snapshot_id,
        anchor: anchor_for(backup),
        owned_elsewhere: Vec::new(),
        external: breaker_relevant(pruned_by(backup.annotations())),
        deletion_timestamp,
        pinned: pinned_repository(backup).is_some(),
        schedule_owned: schedule_owner_ref(backup).is_some(),
    })
}

/// Count the mass-deletion BREAKER-relevant members among `pending`: EXTERNAL
/// (not operator-pruned — [`PendingMember::external`]) AND unacknowledged
/// (`deletion_timestamp` strictly after the clamped `ack`, or `ack` absent).
/// This is exactly the `unacked_pending_for_repo` argument
/// [`crate::snapshot::plan::breaker_state`] expects — every member here already passed
/// `pending_members`' plan-would-`DeleteSnapshot` filter, so an external one is
/// precisely a [`crate::snapshot::plan::counts_toward_breaker`] deletion.
///
/// Operator prunes are excluded (they ride the same batch Job but must never
/// trip the breaker — retention has to keep working during an incident). An
/// acknowledged deletion (`<= ack`) is excluded because the operator has already
/// approved that wave. Fail-safe: an unparseable ack arrives here as `None`
/// (nothing acknowledged), so a bad ack never shrinks this count.
pub fn unacked_breaker_count(
    pending: &[PendingMember],
    ack: Option<chrono::DateTime<chrono::Utc>>,
) -> usize {
    pending
        .iter()
        .filter(|m| m.external && ack.is_none_or(|a| m.deletion_timestamp > a))
        .count()
}

/// The newest `deletion_timestamp` among the EXTERNAL (breaker-relevant) members
/// — the value to surface in the `allow-mass-deletion` ack command, since
/// acknowledging up to it releases every currently-held external deletion for
/// this repository ("I approve what is pending NOW"). `None` when there are no
/// external members (nothing to acknowledge). Operator prunes are excluded: they
/// are never held, so they must not push the surfaced ack value later than the
/// held set requires.
pub fn newest_pending_deletion(pending: &[PendingMember]) -> Option<chrono::DateTime<chrono::Utc>> {
    pending
        .iter()
        .filter(|m| m.external)
        .map(|m| m.deletion_timestamp)
        .max()
}
