//! Per-claim drive decisions (#443): the claim's prime PVC and Job name, what to
//! do with it this pass, and the snapshot decision pinned on its record.

use kopiur_api::{Restore, RestoreClaimPhase, RestoreClaimStatus};

use super::failed_claim_retryable;

/// The prime PVC name for a claimant uid. ONE spelling, because the reaper has
/// to name the same object the driver created, and the legacy-adoption rule
/// reads it back off a LIST.
pub fn prime_pvc_name(consumer_uid: &str) -> String {
    format!("prime-{consumer_uid}")
}

/// Whether a restore mover `Job`'s NAME is re-used across runs.
///
/// Closed (and not a `bool`) because the two answers change how a TERMINATING
/// Job is read, and getting that backwards loses data either way: treat a
/// re-used name as fresh and a reaped-then-re-populated claim reads the outgoing
/// Job's `Succeeded` as its own, rebinding a still-empty prime; treat a fresh
/// name as re-used and a direct restore's TTL-reaped Job has its outcome dropped
/// and the whole restore re-runs over a target the workload may already be
/// writing to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobNameReuse {
    /// One run, one name — a direct restore (the bounded `{restore}`) or a per-claim
    /// populate (`{restore}-populate-{short_hash(uid)}`, #443). A terminating Job
    /// under this name IS this run's, and its mover writes
    /// `status.claims.<pvc>`.
    Fresh,
    /// The pre-#443 shared populate name `{restore}-populate`, reached only when
    /// driving a claim adopted from a legacy status. A terminating Job under it
    /// may belong to a PREVIOUS claim, so wait for the delete to land and create
    /// a fresh one — and its mover, which has no `claimKey`, pins the TOP-LEVEL
    /// `status.resolved`.
    LegacyShared,
}

/// The `status.resolved` a finalizing claim may read, in preference order.
/// Pure + exhaustive over [`JobNameReuse`].
///
/// A `Fresh` claim's mover writes `status.claims.<pvc>.resolved` and nothing
/// else, so it reads its own record and NEVER the top level — that is C1's
/// `resolved_at` no-fallback rule, and relaxing it would let one claim inherit a
/// sibling's (or a legacy) pin and report the wrong snapshot.
///
/// A `LegacyShared` claim is the one exception, and it is why this function
/// exists (#443 review item 5): the adopted `{restore}-populate` Job's work spec
/// carries no `claimKey`, so when its DEFERRED source resolves the mover pins
/// the TOP-LEVEL `status.resolved`. Adoption snapshots that field exactly once —
/// on the first post-upgrade pass, when it is typically still unpinned — so
/// without this fallback the finalize would read `None` and record
/// `NoSnapshotContinue` / "provisioned an empty volume" over a restore that
/// genuinely ran.
pub fn claim_finalize_pin(
    reuse: JobNameReuse,
    claim_pin: Option<kopiur_api::restore::ResolvedRestore>,
    prev_pin: Option<kopiur_api::restore::ResolvedRestore>,
    top_level: Option<kopiur_api::restore::ResolvedRestore>,
) -> Option<kopiur_api::restore::ResolvedRestore> {
    let own = claim_pin.or(prev_pin);
    match reuse {
        JobNameReuse::Fresh => own,
        JobNameReuse::LegacyShared => own.or(top_level),
    }
}

/// What this pass must do with one claim record. Pure model, matched
/// exhaustively by the driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimDrive {
    /// Run the handshake for this claim.
    Drive,
    /// The claim reached a terminal state under the LIVE claimant's uid — leave
    /// it alone.
    ///
    /// Keyed on the record's terminal phase, deliberately NOT on "bound and no
    /// prime": a `Failed` claim is unbound with its prime still standing, so the
    /// latter would re-drive it forever on the 120s cadence. Artifact reaping is
    /// a separate, reason-gated step (see [`claim_artifacts_reapable`](super::claim_artifacts_reapable)) — the
    /// prime of a hijacked populate holds half-written data and must survive.
    Settled,
    /// The record belongs to a DELETED claimant (its uid no longer matches the
    /// live PVC): reap the old claim's artifacts under `stale_uid`, then start
    /// over. Re-creating a claiming PVC is how a failed claim is re-armed.
    ReArm {
        /// The recorded (now dead) claimant uid, which names its prime PVC, Job
        /// and PV.
        stale_uid: String,
    },
}

/// Decide what to do with one claim record against the live claimant's uid.
/// Pure.
///
/// A record with no uid at all (a hand-patched or half-written entry) is never
/// RE-ARMED: there is nothing to reap under an unknown uid. It is then judged on
/// its phase like any other record — DRIVEN when unsettled (so the observed
/// handshake re-derives it), and [`ClaimDrive::Settled`] when its phase is
/// already terminal, which is the conservative direction: re-driving a record
/// that reads `Populated` would re-provision a prime over a claim that is done.
/// Only reachable via a hand-patched status — [`adopt_legacy_claim`](super::adopt_legacy_claim) and the
/// driver both always seed the uid.
///
/// `retryable` is [`failed_claim_retryable`] for this record: a claim that
/// `Failed` only because the repository was unreachable is DRIVEN, so it can
/// move to its retry wait (#813). Every other terminal record stays `Settled`.
/// It never overrides a re-arm, and it is only ever true for a `Failed` record.
pub fn claim_drive(
    record: Option<&RestoreClaimStatus>,
    live_uid: &str,
    retryable: bool,
) -> ClaimDrive {
    let Some(record) = record else {
        return ClaimDrive::Drive;
    };
    match record.uid.as_deref() {
        Some(uid) if uid != live_uid => ClaimDrive::ReArm {
            stale_uid: uid.to_string(),
        },
        // Exhaustive over the claim phase: the terminal three settle (unless a
        // `Failed` one is retryable), everything else is driven. A phase this
        // build cannot read is driven too, so the observed handshake re-derives it.
        Some(_) | None => match record.phase.as_ref() {
            Some(RestoreClaimPhase::Failed) => {
                if retryable {
                    ClaimDrive::Drive
                } else {
                    ClaimDrive::Settled
                }
            }
            Some(RestoreClaimPhase::Populated | RestoreClaimPhase::AlreadyBound) => {
                ClaimDrive::Settled
            }
            Some(
                RestoreClaimPhase::Pending
                | RestoreClaimPhase::Populating
                | RestoreClaimPhase::Rebinding
                | RestoreClaimPhase::Unknown(_),
            )
            | None => ClaimDrive::Drive,
        },
    }
}

/// What to do with each live claimant this pass, in `live` order. Pure.
///
/// #813: a claim that `Failed` only because the repository was unreachable is
/// driven again (this is also what heals one that failed before the upgrade).
/// [`failed_claim_retryable`] is narrow on purpose; see its doc.
pub(in crate::restore) fn claim_plans(
    restore: &Restore,
    live: &[(String, String)],
    prev: &std::collections::BTreeMap<String, RestoreClaimStatus>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<ClaimDrive> {
    let policy = kopiur_api::repository_outage_policy(restore.spec.policy.as_ref());
    live.iter()
        .map(|(claim, uid)| {
            let record = prev.get(claim);
            let retryable = record.is_some_and(|r| failed_claim_retryable(r, policy, now));
            claim_drive(record, uid, retryable)
        })
        .collect()
}

/// Whether this claim's record reads `Failed`. Pure + exhaustive, so a new
/// claim phase must decide which side it is on.
pub(in crate::restore) fn claim_recorded_failed(prev: Option<&RestoreClaimStatus>) -> bool {
    match prev.and_then(|p| p.phase.as_ref()) {
        Some(RestoreClaimPhase::Failed) => true,
        Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Unknown(_),
        )
        | None => false,
    }
}

/// [`crate::restore::pinned_decision`] for ONE claim record (#443) — all four of its arms,
/// keyed on the claim's own pin and phase rather than the Restore's.
///
/// - `resolution: NoSnapshot` pinned → [`crate::restore::Resolution::Empty`].
/// - `kopiaSnapshotID` pinned (with or without the newer `resolution`, so a pin
///   written before that field existed still reads) → `Snapshot`.
/// - Unpinned but the claim already reads `Populated`: the pre-fix `Continue`
///   arm stamped completion without pinning anything, and a snapshot-resolved
///   claim always pins before it can be `Populated` — so the decision WAS
///   "empty". Back-fill it rather than re-resolve, or a snapshot that appeared
///   after the original decision would silently restore over the volume.
/// - Unpinned and `AlreadyBound` is the #233 carve-out: that claim never ran a
///   mover, and the mover is what pins a deferred source. Back-filling
///   `NoSnapshot` there would durably record "this restore decided to come up
///   empty", so a later, legitimate re-creation of the claiming PVC would
///   provision an EMPTY volume instead of restoring.
///
/// Anything else → `None` (resolve now). Pure + exhaustive.
pub fn claim_pinned_decision(record: &RestoreClaimStatus) -> Option<crate::restore::Resolution> {
    use kopiur_api::ResolutionOutcome;
    match &record.resolved {
        Some(r) if r.resolution == Some(ResolutionOutcome::NoSnapshot) => {
            Some(crate::restore::Resolution::Empty)
        }
        Some(r) => r
            .kopia_snapshot_id
            .clone()
            .map(crate::restore::Resolution::Snapshot),
        None => match record.phase.as_ref() {
            Some(RestoreClaimPhase::Populated) => Some(crate::restore::Resolution::Empty),
            None
            | Some(
                RestoreClaimPhase::Pending
                | RestoreClaimPhase::Populating
                | RestoreClaimPhase::Rebinding
                | RestoreClaimPhase::AlreadyBound
                | RestoreClaimPhase::Failed
                | RestoreClaimPhase::Unknown(_),
            ) => None,
        },
    }
}
