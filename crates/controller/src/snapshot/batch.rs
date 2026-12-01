//! Pure decision + filtering helpers for the mass-deletion BATCH delete path
//! (M4/M5 wire real IO — Store scans, batch Job dispatch, throttling; nothing
//! in this module is called yet, `mod batch;` only registers it).
//!
//! One repository-scoped batch Job deletes MANY kopia manifest ids over a
//! single connect, instead of one Job per `Snapshot` CR
//! ([`kopiur_mover::workspec::SnapshotDeleteBatchOp`], M1). This module picks
//! which pending `Snapshot` CRs belong to a batch, when to fire it, and what
//! to name/where to run it — all pure and clock-injected, so the whole
//! decision surface is unit-tested without a cluster.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use kopiur_api::Snapshot;
use kopiur_api::common::{NamespaceDeletePolicy, RepositoryRef};
use kopiur_mover::workspec::SnapshotAnchor;
use kube::{Resource, ResourceExt};

use super::plan::{
    BreakerState, DeletionFacts, DeletionPlan, OwnerState, breaker_relevant,
    effective_deletion_policy, effective_on_schedule_delete, pinned_repository, plan_deletion,
    pruned_by, resolve_origin, schedule_owner_ref,
};

/// The per-repository key + label helpers now live in [`crate::naming`] (the
/// home of `short_hash`/`capped_name`), because the repo-pool concurrency
/// label needs the SAME hash the batch path uses and neither owns the other.
/// Re-exported here so `crate::snapshot::{pinned_repo_key, repo_label}` — the
/// path every existing call site and test uses via `pub use batch::*` — keeps
/// resolving.
pub use crate::naming::{pinned_repo_key, repo_label};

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
    /// Breaker-RELEVANT ([`super::plan::breaker_relevant`]): this member is a
    /// destructive external delete that counts toward / can be held by the
    /// mass-deletion breaker, NOT an exempt operator prune. Unstamped and
    /// `policy-cascade` (which only reaches the counting set as a destructive
    /// delete under an `onNamespaceDelete: Delete` teardown) are external;
    /// `retention`/`failed-history` prunes are not. All ride the same batch Job
    /// (dispatch is identical); this flag lets the count/held-set/ack-value logic
    /// tell them apart without re-deriving pruned-by, and shares its exhaustive
    /// classification with [`super::plan::counts_toward_breaker`] so they never
    /// disagree on which stamps are exempt.
    pub external: bool,
    /// The CR's `metadata.deletionTimestamp`, converted to `chrono`.
    pub deletion_timestamp: chrono::DateTime<chrono::Utc>,
    /// Whether the CR carries a `status.resolved.repository` pin (pre-#255 CRs
    /// have none). The COUNTING set treats a pin-less CR as matching EVERY key
    /// (over-count is fail-safe; see [`repo_matches`]); the FIRE set uses this
    /// to enroll a pin-less PEER into NO repository's batch — only its own
    /// self-fire, whose live repo resolution is authoritative, drains it
    /// ([`fire_eligible`], IMPORTANT-4).
    pub pinned: bool,
    /// Whether the CR carries a `SnapshotSchedule` controller ownerRef
    /// ([`schedule_owner_ref`]). The FIRE set drops a schedule-OWNED peer while
    /// the schedule reflector store is unsynced (its owner state defaults to
    /// `Alive`, turning the cascade guard off — a cascade-retain child would
    /// look fireable); it stays in the COUNTING set regardless
    /// ([`fire_eligible`], IMPORTANT-3a).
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
/// [`super::build::snapshot_anchor`] reads).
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
fn repo_matches(backup: &Snapshot, key: &str) -> bool {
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
pub fn pending_members(
    snapshots: &[Arc<Snapshot>],
    key: &str,
    owner_lookup: impl Fn(&Snapshot) -> OwnerState,
    terminating: &HashSet<String>,
    ns_policy: NamespaceDeletePolicy,
) -> Vec<PendingMember> {
    snapshots
        .iter()
        .filter_map(|s| pending_member_for(s, key, &owner_lookup, terminating, ns_policy))
        .collect()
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
/// [`super::plan::breaker_state`] expects — every member here already passed
/// `pending_members`' plan-would-`DeleteSnapshot` filter, so an external one is
/// precisely a [`super::plan::counts_toward_breaker`] deletion.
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

/// Cap on members in a single batch delete Job. The mover deletes a batch in
/// one bulk kopia call (one repository open), so a bigger batch is cheap; the
/// binding limit for realistic source paths is [`BATCH_ITEMS_BYTE_BUDGET`].
pub const MAX_BATCH_MEMBERS: usize = 1000;
/// Serialized-size budget for one batch's members (the work spec's `items`):
/// 80 KiB. The work spec rides a pod env var, and the Job builder refuses one
/// over [`kopiur_mover::jobs::MAX_WORK_SPEC_BYTES`] (100 KiB, under Linux's
/// 128 KiB `MAX_ARG_STRLEN`). The rest is headroom for the connect spec and
/// envelope. With long source paths this binds well before
/// [`MAX_BATCH_MEMBERS`].
pub const BATCH_ITEMS_BYTE_BUDGET: usize = 80 * 1024;
// At least 16 KiB of the work-spec cap must stay free for the connect spec and
// envelope around the items: checked at compile time.
const _: () =
    assert!(BATCH_ITEMS_BYTE_BUDGET + 16 * 1024 <= kopiur_mover::jobs::MAX_WORK_SPEC_BYTES);

/// The serialized size of one member as a work-spec item, plus its separator.
pub fn delete_item_bytes(m: &PendingMember) -> usize {
    let item = kopiur_mover::workspec::SnapshotDeleteItem {
        snapshot_id: m.snapshot_id.clone(),
        anchor: m.anchor.clone(),
    };
    serde_json::to_vec(&item).map_or(usize::MAX, |v| v.len() + 1)
}

/// How long a burst of pending deletions is allowed to accumulate before it
/// fires (bounded latency vs. bounded batching — small bursts still coalesce).
pub const BATCH_QUIET_WINDOW: Duration = Duration::from_secs(10);

/// `activeDeadlineSeconds` of a snapshot-delete batch Job: 30 minutes. Batches
/// are single-flight per repository (`spec.concurrency.maxConcurrentDeleteJobs`,
/// default 1), so a Job that hangs blocks every later wave for its repository
/// until it ends. The blanket 48h mover deadline
/// ([`kopiur_mover::jobs::DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS`]) would make that
/// two days. A healthy batch is one listing plus one bulk `kopia snapshot
/// delete` and finishes in seconds to minutes. A Job that hits this deadline
/// fails, and its members re-fire in a fresh wave after the failed-Job backoff.
pub const BATCH_DELETE_DEADLINE_SECONDS: i64 = 30 * 60;

/// The [`JobLimits`](kopiur_mover::jobs::JobLimits) of a snapshot-delete batch
/// Job: the short [`BATCH_DELETE_DEADLINE_SECONDS`], and NO
/// `ttlSecondsAfterFinished` because reaping is explicit (the dispatcher and
/// sweep own it), so a member reconcile can always observe the terminal Job.
pub fn batch_job_limits() -> kopiur_mover::jobs::JobLimits {
    kopiur_mover::jobs::JobLimits {
        active_deadline_seconds: Some(BATCH_DELETE_DEADLINE_SECONDS),
        ttl_seconds_after_finished: None,
        ..kopiur_mover::jobs::JobLimits::default()
    }
}

/// Everything the FIRE-eligibility filter ([`fire_eligible`]) needs, all pure.
///
/// The counting set ([`pending_members`]) is maximally INCLUSIVE — over-count
/// trips the breaker EARLIER, and an extra candidate is still gated downstream,
/// so over-counting is the fail-safe direction there. The FIRE set is the polar
/// opposite: maximally EXCLUSIVE. An excluded member is not deleted this pass; it
/// merely requeues and is retried (draining via its OWN reconcile's self-fire, or
/// once the excluding condition clears), so UNDER-firing is the fail-safe
/// direction here. Every field below narrows the FIRE set past the counting set.
pub struct FireEligibility<'a> {
    /// The triggering CR's uid. It is ALWAYS fireable: the finalizer path
    /// ([`super::handle_deletion`]) already authorized it with LIVE fallbacks
    /// (its owner/breaker/namespace state resolved authoritatively, not from a
    /// possibly-cold store), and the repo the batch targets IS its own live
    /// resolution. The exclusions below therefore apply only to PEERS swept in
    /// by the inclusive counting set.
    pub self_uid: &'a str,
    /// The repository's mass-deletion breaker threshold (`0` disables it).
    pub threshold: u32,
    /// The repository's `allow-mass-deletion` ack, parsed + clock-skew-clamped
    /// exactly as the breaker does ([`super::plan::parse_mass_deletion_ack`]).
    pub ack: Option<chrono::DateTime<chrono::Utc>>,
    /// The repository's namespace-deletion cascade policy — a terminating-
    /// namespace peer is fireable ONLY under `Delete`.
    pub on_namespace_delete: NamespaceDeletePolicy,
    /// The member namespaces excluded from an `Orphan` peer's fire: `confirmed`
    /// terminating ∪ `unreadable` (resolved once per distinct namespace by the
    /// caller). An `onNamespaceDelete: Orphan` peer whose namespace is terminating
    /// OR unreadable plans `OrphanSnapshot` on its OWN reconcile and must never be
    /// deleted by a peer's fire, so both go here ([`fire_namespace_ok`]).
    pub terminating_namespaces: &'a HashSet<String>,
    /// The member namespaces whose terminating-ness could NOT be read at fire time
    /// (a `namespace_is_terminating` GET erred). A peer in such a namespace is
    /// EXCLUDED from the FIRE set OUTRIGHT ([`fire_namespace_readable_ok`]),
    /// regardless of `on_namespace_delete`: we cannot confirm the namespace is
    /// terminating, so we must not delete a peer on the assumption that it is (its
    /// own self-fire, whose LIVE namespace read resolves to NOT-terminating via
    /// `unwrap_or(false)`, drains it correctly). Such a member is still COUNTED
    /// toward the breaker (over-count is fail-safe). This set is a subset of
    /// `terminating_namespaces`, so an `Orphan` peer is withheld by that exclusion
    /// as well — belt-and-braces.
    pub unreadable_namespaces: &'a HashSet<String>,
    /// Whether the `SnapshotSchedule` reflector store is synced. While `false`,
    /// a schedule-owned EXTERNAL peer is excluded (its owner state would default
    /// to `Alive`, disabling the cascade guard).
    pub schedule_synced: bool,
}

/// The FIRE set: the subset of the inclusive `pending` (counting) set that this
/// reconcile may actually enroll into a new batch Job. Maximally EXCLUSIVE
/// (fail-safe = under-fire) — the four review findings, one pass:
///
/// - CRITICAL-1: while the breaker is TRIPPING (`threshold > 0 && unacked >=
///   threshold`, counted over the FULL pending set), a HELD external peer
///   (`external && deletion_timestamp > ack`) is excluded — a breaker-exempt
///   trigger (an operator prune, or an acked older wave) must never drain the
///   held wave's kopia data without an ack.
/// - IMPORTANT-2: a peer whose namespace is terminating is excluded unless the
///   repository's `onNamespaceDelete` is `Delete` (an `Orphan`-destined member
///   plans `OrphanSnapshot` on its own reconcile — never delete it here). A peer
///   whose namespace was UNREADABLE at fire time is excluded outright, whatever
///   the policy — an unconfirmed terminating state must never authorize a peer's
///   destructive delete ([`fire_namespace_readable_ok`]).
/// - IMPORTANT-3a: while the schedule store is unsynced, a schedule-owned
///   EXTERNAL peer is excluded (cascade-retain-destined children would look
///   fireable when the owner lookup defaults to `Alive`).
/// - IMPORTANT-4: a pin-less PEER is excluded — the counting set matches it to
///   EVERY repo key, but its `{snapshot_id, anchor}` must not ride an UNRELATED
///   repo's batch (against a replication TARGET that deletes the replica).
///
/// The triggering `self_uid` bypasses every exclusion (see [`FireEligibility`]).
pub fn fire_eligible(pending: Vec<PendingMember>, cx: &FireEligibility<'_>) -> Vec<PendingMember> {
    // Whether the breaker is tripping is decided over the FULL (inclusive)
    // pending set — before any fire-path narrowing — so a peer's held-ness is
    // judged against the same total the breaker itself would see.
    let unacked = unacked_breaker_count(&pending, cx.ack);
    let breaker_tripping = cx.threshold > 0 && unacked >= cx.threshold as usize;
    pending
        .into_iter()
        .filter(|m| {
            m.uid == cx.self_uid
                || (fire_pin_ok(m)
                    && fire_schedule_ok(m, cx.schedule_synced)
                    && fire_namespace_readable_ok(m, cx.unreadable_namespaces)
                    && fire_namespace_ok(m, cx.terminating_namespaces, cx.on_namespace_delete)
                    && fire_breaker_ok(m, breaker_tripping, cx.ack))
        })
        .collect()
}

/// IMPORTANT-4: a pin-less PEER enrolls into NO repo's batch (only its own
/// self-fire, whose live resolution is authoritative, drains it).
fn fire_pin_ok(m: &PendingMember) -> bool {
    m.pinned
}

/// IMPORTANT-3a: exclude a schedule-owned EXTERNAL peer while the schedule store
/// is unsynced. A PRUNE bypasses the cascade guard entirely (owner state is
/// irrelevant to it), so it is never withheld here — retention must keep working
/// even during the store's startup window.
fn fire_schedule_ok(m: &PendingMember, schedule_synced: bool) -> bool {
    schedule_synced || !m.external || !m.schedule_owned
}

/// IMPORTANT-2 (readable half): a peer whose namespace could NOT be read as
/// terminating at fire time is NEVER fireable by a peer — we cannot confirm the
/// namespace is being torn down, so a destructive delete must not ride an
/// unconfirmed assumption (its own self-fire, whose LIVE read fails to
/// NOT-terminating, drains it). Independent of `onNamespaceDelete`: an unreadable
/// namespace is withheld under `Delete` too (unlike a CONFIRMED-terminating one).
fn fire_namespace_readable_ok(m: &PendingMember, unreadable: &HashSet<String>) -> bool {
    !unreadable.contains(&m.namespace)
}

/// IMPORTANT-2: a terminating-namespace peer is fireable only under
/// `onNamespaceDelete: Delete`. Exhaustive over [`NamespaceDeletePolicy`] so a
/// new policy variant cannot compile until its fire-eligibility is decided.
fn fire_namespace_ok(
    m: &PendingMember,
    terminating: &HashSet<String>,
    policy: NamespaceDeletePolicy,
) -> bool {
    if !terminating.contains(&m.namespace) {
        return true;
    }
    match policy {
        NamespaceDeletePolicy::Delete => true,
        NamespaceDeletePolicy::Orphan => false,
    }
}

/// CRITICAL-1: while the breaker is tripping, a HELD external peer is excluded.
/// A member is NOT held iff it is a prune (`!external`) or acknowledged
/// (`deletion_timestamp <= ack`). Below threshold (or threshold 0) nothing is
/// excluded — sub-threshold externals were always allowed.
fn fire_breaker_ok(
    m: &PendingMember,
    breaker_tripping: bool,
    ack: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    if !breaker_tripping {
        return true;
    }
    !m.external || ack.is_some_and(|a| m.deletion_timestamp <= a)
}

/// Whether an authoritative bounded (`limit=1`) `SnapshotSchedule` LIST proves
/// the reflector store *trivially* synced. The fire-path schedule exclusion
/// (IMPORTANT-3a) is released by [`super::Context::mark_schedule_synced`], flipped
/// from a SnapshotSchedule reconcile — which NEVER runs on a cluster with zero
/// SnapshotSchedules. An empty authoritative LIST proves there is nothing for the
/// store to be behind on, so the flag can be flipped at startup:
///
/// - `Some(0)` (empty cluster) ⇒ flip.
/// - `Some(n > 0)` ⇒ don't (a reconcile will flip it).
/// - `None` (the LIST failed) ⇒ don't — leave it unsynced (fail-safe: never read
///   a cold store as "no schedule owners").
pub fn empty_schedule_list_proves_synced(item_count: Option<usize>) -> bool {
    item_count == Some(0)
}

/// The subset of `pending` eligible for a NEW batch: excludes any UID already
/// `covered` by a non-FAILED batch Job ([`covered_uids`] — LIVE or SUCCEEDED). THE
/// NO-OVERLAP INVARIANT: a member rides at most one non-terminal-failed batch — this
/// prevents double-enrollment (an anchor-heal double-delete hazard for a LIVE job, a
/// wasteful re-delete / oldest-first stall for a SUCCEEDED-but-draining one). The
/// NEXT wave takes the next [`MAX_BATCH_MEMBERS`], but only once the repository's
/// delete-Job cap admits it (`spec.concurrency.maxConcurrentDeleteJobs`, default
/// 1: waves run one at a time; see [`crate::pool::DeleteAdmissionLedger`]).
pub fn fireable_members(
    pending: Vec<PendingMember>,
    covered_uids: &HashSet<String>,
) -> Vec<PendingMember> {
    pending
        .into_iter()
        .filter(|m| !covered_uids.contains(&m.uid))
        .collect()
}

/// Whether/what to fire for a repository's fireable set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchFire {
    /// Fire now: oldest-first, truncated to the batch size cap.
    Fire(Vec<PendingMember>),
    /// Not yet — the burst may still be growing.
    Accumulate {
        /// Retry after this long (the remaining quiet window for the oldest
        /// fireable member).
        retry_in: Duration,
    },
}

/// Deterministic, clock-injected: fire when the oldest fireable member's
/// `deletionTimestamp` is `>= quiet_window` old, OR `fireable.len() >= max`.
/// `Accumulate`'s `retry_in` is the remaining window for the oldest member.
pub fn batch_fire_decision(
    fireable: &[PendingMember],
    now: chrono::DateTime<chrono::Utc>,
    quiet_window: Duration,
    max: usize,
) -> BatchFire {
    let Some(oldest) = fireable.iter().map(|m| m.deletion_timestamp).min() else {
        return BatchFire::Accumulate {
            retry_in: quiet_window,
        };
    };
    let age = (now - oldest).to_std().unwrap_or(Duration::ZERO);
    if fireable.len() >= max || age >= quiet_window {
        return BatchFire::Fire(oldest_first_truncated(fireable, max));
    }
    BatchFire::Accumulate {
        retry_in: quiet_window.saturating_sub(age),
    }
}

fn oldest_first_truncated(fireable: &[PendingMember], max: usize) -> Vec<PendingMember> {
    let mut sorted: Vec<PendingMember> = fireable.to_vec();
    // UID tiebreak on equal `deletionTimestamp`s: two Snapshots deleted in the
    // same wall-clock second must truncate the SAME way on every reconcile, or
    // the deterministic batch name (`batch_job_name`) would flap between waves
    // and defeat the 409 single-flight dedup.
    sorted.sort_by(|a, b| {
        a.deletion_timestamp
            .cmp(&b.deletion_timestamp)
            .then_with(|| a.uid.cmp(&b.uid))
    });
    sorted.truncate(max);
    within_byte_budget(sorted)
}

/// The longest oldest-first prefix whose serialized items fit
/// [`BATCH_ITEMS_BYTE_BUDGET`], and always at least one member: an oversized
/// member fires alone (and the Job builder names the problem) rather than
/// wedging the whole queue behind it. A prefix of an already-deterministic
/// order, so the wave (and its Job name) is stable across reconciles.
fn within_byte_budget(mut sorted: Vec<PendingMember>) -> Vec<PendingMember> {
    let mut used = 0usize;
    let fit = sorted
        .iter()
        .take_while(|m| {
            used = used.saturating_add(delete_item_bytes(m));
            used <= BATCH_ITEMS_BYTE_BUDGET
        })
        .count();
    sorted.truncate(fit.max(1));
    sorted
}

/// Deterministic name: same member set (sorted UIDs) => same name. Joins the
/// sorted UIDs with `-` (DNS-safe regardless of UID shape) and lets
/// [`crate::naming::capped_job_name`] cap+hash — its internal hash is 64-bit
/// FNV-1a, avoiding the 32-bit `short_hash` collision risk for a set-identity
/// name. At most 57 characters, so Kubernetes 1.37's `<job>-pgt-0` pod-group
/// template stays a valid name (#547; this was `capped_name`'s 62-63 before).
///
/// Changing the scheme is upgrade-safe: the name is only the 409 single-flight
/// dedup key and the admission-ledger key. An in-flight Job created under the
/// old name is still found (LIST by [`crate::consts::DELETE_REPO_LABEL`]) and
/// still covers its members (the delete-members annotation), so it is never
/// re-fired.
///
/// PRECONDITION: `members` is non-empty. The only caller passes a
/// [`BatchFire::Fire`] payload, which [`batch_fire_decision`] only ever produces
/// non-empty — an empty set would collapse to a repo-only name SHARED across
/// waves, breaking single-flight.
pub fn batch_job_name(repo: &RepositoryRef, members: &[PendingMember]) -> String {
    debug_assert!(
        !members.is_empty(),
        "batch_job_name requires a non-empty member set (Fire is non-empty by construction)"
    );
    let mut uids: Vec<&str> = members.iter().map(|m| m.uid.as_str()).collect();
    uids.sort_unstable();
    let full = format!("snapdel-{}-{}", repo_label(repo), uids.join("-"));
    crate::naming::capped_job_name(&full)
}

/// Requeue mapping for the deletion path (single source of truth): an enum ->
/// `Duration` fn so call sites can't fat-finger durations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionRequeue {
    /// This CR is already a member of a live batch Job — poll it.
    LiveJob,
    /// Throttled behind the concurrent-batch-Job cap.
    Throttled,
    /// The batch Job failed; back off before retrying.
    JobFailed,
    /// Held by the mass-deletion breaker.
    Held,
    /// Still accumulating a burst; retry after the window remainder.
    Accumulating(Duration),
}

/// The concrete backoff for a [`DeletionRequeue`] reason.
pub fn deletion_requeue(r: DeletionRequeue) -> Duration {
    match r {
        DeletionRequeue::LiveJob => Duration::from_secs(15),
        DeletionRequeue::Throttled => Duration::from_secs(30),
        DeletionRequeue::JobFailed => Duration::from_secs(60),
        DeletionRequeue::Held => Duration::from_secs(300),
        DeletionRequeue::Accumulating(d) => d,
    }
}

// --- Batch Job classification (the dispatcher's pure decision layer, M5a) ---

/// The terminal (or not) state of a batch delete Job, distilled from its
/// Kubernetes `status` by [`super::batch_job_view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchJobState {
    /// Not yet terminal (pending or running).
    Live,
    /// Completed successfully — every targeted member was deleted.
    Succeeded,
    /// Terminal failure — at least one member's delete failed.
    Failed,
}

/// A batch delete Job reduced to exactly what the pure classifiers need: its
/// name, the member `Snapshot` UIDs it covers (from
/// [`crate::consts::DELETE_MEMBERS_ANNOTATION`]), its terminal state, and when it
/// went terminal (for the failed-Job reap age). Built by [`super::batch_job_view`]
/// from a live `Job`, so every classifier here is unit-tested without a cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchJobView {
    /// The Job's `metadata.name`.
    pub name: String,
    /// The member `Snapshot` UIDs (the annotation's comma-joined set).
    pub members: Vec<String>,
    /// Terminal state.
    pub state: BatchJobState,
    /// When it went terminal — completion time (success) or the `Failed`
    /// condition's transition time. `None` while `Live` (or a malformed status).
    pub terminal_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// What a deleting `Snapshot` should do this reconcile, decided purely from the
/// batch Jobs covering (or not) its UID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberDisposition {
    /// A LIVE batch Job covers this UID — poll it.
    LiveMember,
    /// A SUCCEEDED batch Job covers this UID — its kopia snapshot is deleted;
    /// release the finalizer.
    SucceededMember,
    /// A FAILED batch Job covers this UID — record the failure and back off.
    FailedMember,
    /// No batch Job covers this UID. `live_batch_exists` is `true` when SOME live
    /// batch Job exists for the repository (this CR just isn't a member) — the
    /// dispatcher then polls rather than tight-looping when it cannot yet fire.
    NotAMember {
        /// Whether any live batch Job exists for this repository.
        live_batch_exists: bool,
    },
}

/// Classify a deleting `Snapshot` (by `this_uid`) against the batch Jobs LISTed
/// for its repository. Precedence is fail-safe: SUCCEEDED (delete confirmed) wins
/// over LIVE (retry in flight) wins over FAILED (needs another wave), so the
/// finalizer is released ONLY on a confirmed success, and a live retry is
/// preferred to reporting failure. A UID in no Job is `NotAMember`, carrying
/// whether any live batch exists for the repo.
pub fn member_disposition(this_uid: &str, jobs: &[BatchJobView]) -> MemberDisposition {
    // Fold every covering Job's state via an EXHAUSTIVE match over
    // `BatchJobState` (no `==`/`matches!` that would silently ignore a future
    // variant): a new state cannot compile until its coverage is decided here.
    let (mut succeeded, mut live, mut failed, mut any_live) = (false, false, false, false);
    for j in jobs {
        let covers = j.members.iter().any(|u| u == this_uid);
        match j.state {
            BatchJobState::Succeeded => succeeded |= covers,
            BatchJobState::Live => {
                live |= covers;
                any_live = true;
            }
            BatchJobState::Failed => failed |= covers,
        }
    }
    // Fail-safe precedence: SUCCEEDED (delete confirmed) > LIVE (retry in flight)
    // > FAILED (needs another wave) — so the finalizer releases ONLY on a
    // confirmed success and a live retry is preferred to reporting failure.
    if succeeded {
        MemberDisposition::SucceededMember
    } else if live {
        MemberDisposition::LiveMember
    } else if failed {
        MemberDisposition::FailedMember
    } else {
        MemberDisposition::NotAMember {
            live_batch_exists: any_live,
        }
    }
}

/// The UIDs already covered by a NON-FAILED batch Job — LIVE (delete in flight) or
/// SUCCEEDED (delete done; the member is merely awaiting its own reconcile to release
/// its finalizer and drain) — the no-overlap exclusion set for [`fireable_members`].
///
/// Excluding SUCCEEDED-covered members too (not only LIVE) is load-bearing: such a
/// member is STILL "pending" to [`pending_members`] (its finalizer is present) even
/// though its kopia snapshot is already gone, so without this exclusion a fresh wave
/// fired before it drains would RE-ENROLL it. That re-enrollment is a wasteful
/// idempotent re-delete in the small case, and — once [`MAX_BATCH_MEMBERS`] truncates
/// oldest-first — a throughput STALL in the large case: every new wave keeps
/// re-selecting the oldest already-deleted members and 409s (or re-deletes) them
/// instead of draining the backlog, serializing a mass deletion behind each wave's
/// finalizer release. Mirrors [`member_disposition`]'s precedence (SUCCEEDED and LIVE
/// both win over FAILED): a member is re-fireable only when its sole coverage is a
/// FAILED job (or none), so a genuine retry is never blocked. Derived from the SAME
/// LIST [`member_disposition`] reads, so the two can never disagree.
pub fn covered_uids(jobs: &[BatchJobView]) -> HashSet<String> {
    let mut covered = HashSet::new();
    for j in jobs {
        // EXHAUSTIVE over `BatchJobState` (not `matches!`): a new terminal state
        // must decide here whether it covers its members, never fall through.
        let covers = match j.state {
            BatchJobState::Live | BatchJobState::Succeeded => true,
            BatchJobState::Failed => false,
        };
        if covers {
            covered.extend(j.members.iter().cloned());
        }
    }
    covered
}

/// A terminal batch Job the dispatcher should reap, and which whole-Job outcome
/// metric to record at the (single) reap point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapTarget {
    /// The Job to delete.
    pub name: String,
    /// The metric to bump — the ONLY place a whole-Job outcome is counted.
    pub outcome: crate::metrics::BatchJobOutcome,
    /// The reaped Job's member count. For a FAILED Job this is the single point
    /// where `kopiur_snapshot_delete_batch_members{outcome="failed"}` is emitted
    /// (once, for every member of the reaped failed Job) — a failed member never
    /// drains its own finalizer, so it has no per-member emission site of its own
    /// (a SUCCEEDED Job's members each emit `deleted` as they drain, so this
    /// count is unused for that outcome).
    pub members: usize,
}

/// A failed batch Job is reaped once it has been terminal this long — a bounded
/// back-off before its members re-fire a fresh wave, matching
/// [`deletion_requeue`]`(`[`DeletionRequeue::JobFailed`]`)`.
pub const FAILED_BATCH_REAP_AGE: Duration = Duration::from_secs(60);

/// Select the terminal batch Jobs eligible to be reaped NOW (batch Jobs carry no
/// `ttlSecondsAfterFinished` — reaping is explicit):
///
/// - a SUCCEEDED Job once NONE of its members still hold the cleanup finalizer
///   (`finalizer_holding`, from the snapshot store) — every member has drained,
///   so deleting the Job cannot strand a member that has not yet observed the
///   success (its own reconcile releases its finalizer off the SUCCEEDED Job
///   first, and the store reflects that before this fires);
/// - a FAILED Job once it has been terminal for `failed_min_age`
///   ([`FAILED_BATCH_REAP_AGE`]) — a bounded back-off before its still-held
///   members re-fire (kopia delete is idempotent, so the retry is safe).
///
/// LIVE Jobs are never reaped. A `None`/future-dated `terminal_at` (missing or
/// clock-skewed status) is treated as not-yet-old-enough — fail-safe: the sweep
/// backstop reaps a genuinely-leaked timestamp-less Job later.
pub fn reap_targets(
    jobs: &[BatchJobView],
    finalizer_holding: &HashSet<String>,
    now: chrono::DateTime<chrono::Utc>,
    failed_min_age: Duration,
) -> Vec<ReapTarget> {
    jobs.iter()
        .filter_map(|j| match j.state {
            BatchJobState::Live => None,
            BatchJobState::Succeeded => j
                .members
                .iter()
                .all(|u| !finalizer_holding.contains(u))
                .then(|| ReapTarget {
                    name: j.name.clone(),
                    outcome: crate::metrics::BatchJobOutcome::Succeeded,
                    members: j.members.len(),
                }),
            BatchJobState::Failed => j
                .terminal_at
                .is_some_and(|t| {
                    now.signed_duration_since(t)
                        .to_std()
                        .is_ok_and(|age| age >= failed_min_age)
                })
                .then(|| ReapTarget {
                    name: j.name.clone(),
                    outcome: crate::metrics::BatchJobOutcome::Failed,
                    members: j.members.len(),
                }),
        })
        .collect()
}

#[cfg(test)]
mod tests;
