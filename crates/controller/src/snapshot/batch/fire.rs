//! WHEN a batch fires: per-member fire eligibility, the batch-level fire
//! decision, and the requeue the deletion handler takes meanwhile.

use std::collections::HashSet;
use std::time::Duration;

use kopiur_api::common::NamespaceDeletePolicy;

use super::{PendingMember, oldest_first_truncated, unacked_breaker_count};

/// Everything the FIRE-eligibility filter ([`fire_eligible`]) needs, all pure.
///
/// The counting set ([`pending_members`](super::pending_members)) is maximally INCLUSIVE — over-count
/// trips the breaker EARLIER, and an extra candidate is still gated downstream,
/// so over-counting is the fail-safe direction there. The FIRE set is the polar
/// opposite: maximally EXCLUSIVE. An excluded member is not deleted this pass; it
/// merely requeues and is retried (draining via its OWN reconcile's self-fire, or
/// once the excluding condition clears), so UNDER-firing is the fail-safe
/// direction here. Every field below narrows the FIRE set past the counting set.
pub struct FireEligibility<'a> {
    /// The triggering CR's uid. It is ALWAYS fireable: the finalizer path
    /// ([`crate::snapshot::handle_deletion`]) already authorized it with LIVE fallbacks
    /// (its owner/breaker/namespace state resolved authoritatively, not from a
    /// possibly-cold store), and the repo the batch targets IS its own live
    /// resolution. The exclusions below therefore apply only to PEERS swept in
    /// by the inclusive counting set.
    pub self_uid: &'a str,
    /// The repository's mass-deletion breaker threshold (`0` disables it).
    pub threshold: u32,
    /// The repository's `allow-mass-deletion` ack, parsed + clock-skew-clamped
    /// exactly as the breaker does ([`crate::snapshot::plan::parse_mass_deletion_ack`]).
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
/// (IMPORTANT-3a) is released by [`crate::snapshot::Context::mark_schedule_synced`], flipped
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
/// `covered` by a non-FAILED batch Job ([`covered_uids`](super::covered_uids) — LIVE or SUCCEEDED). THE
/// NO-OVERLAP INVARIANT: a member rides at most one non-terminal-failed batch — this
/// prevents double-enrollment (an anchor-heal double-delete hazard for a LIVE job, a
/// wasteful re-delete / oldest-first stall for a SUCCEEDED-but-draining one). The
/// NEXT wave takes the next [`MAX_BATCH_MEMBERS`](super::MAX_BATCH_MEMBERS), but only once the repository's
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
