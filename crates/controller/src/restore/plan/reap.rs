//! Reaping decisions: when a settled claim's artifacts, the Restore's mover
//! credentials and its Jobs are safe to clean up.

use kopiur_api::{Restore, RestoreClaimPhase, RestoreClaimStatus, RestorePhase, RestoreTarget};

use super::claim_artifacts_reapable;

/// Whether a SETTLED claim's leftover populate artifacts may be swept on the
/// steady pass. Pure + exhaustive over the record's phase.
///
/// This is NARROWER than [`claim_artifacts_reapable`] on purpose, and the
/// difference is the #443 review's item 2. The steady sweep exists for ONE
/// shape: a `Populated`/`AlreadyBound` claim whose finalize crashed between
/// stripping the PV annotation and deleting the prime, leaving an orphan nothing
/// else will collect.
///
/// A **`Failed`** claim's artifacts are emphatically NOT that. Its record names
/// its mover `Job` and tells the user to read the Job/pod logs; restore movers
/// carry no TTL, so pre-#443 that Job (and the partially-written prime) survived
/// until the user acted, because `Failed` was terminal at the reconcile guard.
/// Sweeping them 120 s later would delete the evidence the message points at.
/// They are reclaimed when the claim is re-armed or its record is dropped — i.e.
/// when the user deletes and re-creates the claiming PVC, which is exactly the
/// documented remedy.
pub fn settled_artifacts_reapable(record: &RestoreClaimStatus) -> bool {
    match record.phase.as_ref() {
        Some(RestoreClaimPhase::Populated | RestoreClaimPhase::AlreadyBound) => {
            claim_artifacts_reapable(record.reason.as_deref())
        }
        Some(RestoreClaimPhase::Failed) => false,
        // Not reachable: `claim_drive` only answers `Settled` for a phase that
        // `RestoreClaimPhase::is_terminal` accepts, which is exactly the three
        // arms above. Encoded as "leave it alone" rather than a panic — a
        // hand-patched status must not be able to crash the reconcile loop, and
        // never touching an artifact is the safe answer to a state we did not
        // predict.
        None
        | Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Unknown(_),
        ) => false,
    }
}

/// Whether this Restore's projected credential copy has already been reclaimed
/// since its last mover launch (`status.cleanup.credsReapedAt` is set; the
/// launch clears it). Pure.
pub(in crate::restore) fn creds_reaped(status: Option<&kopiur_api::RestoreStatus>) -> bool {
    status
        .and_then(|s| s.cleanup.as_ref())
        .is_some_and(|c| c.creds_reaped_at.is_some())
}

/// Whether the status this pass started from shows NO mover in flight, so a
/// reap attempt (one Job LIST) is worth making. Pure, and only a cost gate:
/// the Job list in the reap is what actually decides. A stale status delays the
/// reap by one reconcile; it can never reap under a live Job.
///
/// `Pending` counts as worth trying on purpose: a restore waiting to retry
/// after a repository outage has no Job, and its copy should not sit in the
/// namespace for the whole outage.
pub(in crate::restore) fn creds_reap_worth_trying(restore: &Restore) -> bool {
    let status = restore.status.as_ref();
    match &restore.spec.target {
        RestoreTarget::Populator(_) => status.is_none_or(|st| {
            st.claims.values().all(|c| match c.phase.as_ref() {
                Some(RestoreClaimPhase::Populating | RestoreClaimPhase::Rebinding) => false,
                Some(
                    RestoreClaimPhase::Pending
                    | RestoreClaimPhase::Populated
                    | RestoreClaimPhase::AlreadyBound
                    | RestoreClaimPhase::Failed
                    | RestoreClaimPhase::Unknown(_),
                )
                | None => true,
            })
        }),
        RestoreTarget::Pvc(_) | RestoreTarget::PvcRef(_) | RestoreTarget::StreamExec(_) => {
            match status.and_then(|st| st.phase.as_ref()) {
                Some(RestorePhase::Restoring) => false,
                Some(
                    RestorePhase::Pending
                    | RestorePhase::Resolving
                    | RestorePhase::Completed
                    | RestorePhase::Failed
                    | RestorePhase::Unknown(_),
                )
                | None => true,
            }
        }
    }
}

/// Whether every mover Job this Restore owns has finished (or it owns none).
/// Pure. Matching on the controller ownerRef uid covers the direct Job, every
/// per-claim `<restore>-populate-<hash>` Job and the legacy shared name without
/// knowing any of their names. A Job owned by another CR is ignored: it loads
/// that CR's copy, not this one.
pub(in crate::restore) fn restore_jobs_all_finished(
    jobs: &[k8s_openapi::api::batch::v1::Job],
    restore_uid: &str,
) -> bool {
    jobs.iter()
        .filter(|j| {
            j.metadata.owner_references.as_ref().is_some_and(|refs| {
                refs.iter()
                    .any(|o| o.controller == Some(true) && o.uid == restore_uid)
            })
        })
        .all(|j| crate::snapshot::job_terminal_state(j).is_some())
}
