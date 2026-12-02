//! [`ClaimReason`]: the closed vocabulary of reasons a claim record carries, and
//! which of them leave the claim's artifacts safe to reap.

/// The reason vocabulary a populator claim record carries.
///
/// An enum rather than string compares because one of these decisions is
/// destructive: [`Self::PopulateHijacked`] leaves its prime PVC standing ON
/// PURPOSE (it holds half-written data a human may want), and the reaper must
/// refuse it. A `reason == "PopulateHijacked"` test would silently stop matching
/// the day the literal moved; an exhaustive match over this enum cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimReason {
    /// No PVC claims the populator yet.
    AwaitingPvcDataSourceRef,
    /// A `WaitForFirstConsumer` claimant has no scheduling hint yet.
    AwaitingPodSchedule,
    /// The source snapshot has not appeared and the wait window is open.
    WaitingForSnapshot,
    /// The repository is not `Ready`.
    RepositoryNotReady,
    /// The repository is suspended (`spec.suspend: true`, #689).
    RepositorySuspended,
    /// The referent the repository is derived from does not exist.
    RestoreReferentMissing,
    /// The source resolved to a concrete snapshot.
    SourceResolved,
    /// A mover is writing this claim's prime PVC.
    PopulatingPrimePvc,
    /// Deploy-or-restore: no snapshot matched and `Continue` chose empty.
    NoSnapshotContinue,
    /// This claim's populate landed and the claim is bound to it.
    RestoreSucceeded,
    /// The claim was already bound — a truthful no-op (#233).
    TargetAlreadyBound,
    /// A previously no-op'd populator's claim was re-created, so it re-resolves.
    ClaimRecreated,
    /// The mover `Job` failed.
    MoverJobFailed,
    /// The mover pod could not start within its deadline.
    MoverPodWedged,
    /// The claim was bound out from under a RUNNING populate.
    PopulateHijacked,
    /// `onMissingSnapshot: Fail` fired.
    SnapshotNotFound,
    /// The per-PVC kopia source path could not be derived (#443).
    SourcePathAmbiguous,
    /// Our rebind was issued but a different volume won the claim.
    LostRebind,
    /// The mover could not reach the repository; the claim runs again once the
    /// repository is `Ready` and its backoff has passed (#813).
    AwaitingRepositoryRetry,
    /// The claim stopped retrying after a repository outage: the attempt cap
    /// or the time limit of `policy.repositoryRetry` was reached (#813).
    RepositoryRetriesExhausted,
}

impl ClaimReason {
    /// Every reason, so the parse/label round-trip is a tripwire rather than a
    /// hand-maintained list.
    pub const ALL: &'static [Self] = &[
        Self::AwaitingPvcDataSourceRef,
        Self::AwaitingPodSchedule,
        Self::WaitingForSnapshot,
        Self::RepositoryNotReady,
        Self::RepositorySuspended,
        Self::RestoreReferentMissing,
        Self::SourceResolved,
        Self::PopulatingPrimePvc,
        Self::NoSnapshotContinue,
        Self::RestoreSucceeded,
        Self::TargetAlreadyBound,
        Self::ClaimRecreated,
        Self::MoverJobFailed,
        Self::MoverPodWedged,
        Self::PopulateHijacked,
        Self::SnapshotNotFound,
        Self::SourcePathAmbiguous,
        Self::LostRebind,
        Self::AwaitingRepositoryRetry,
        Self::RepositoryRetriesExhausted,
    ];

    /// The stored string for this reason. Exhaustive; every value comes from
    /// [`crate::consts`] so a reason written in one place and compared in another
    /// can never drift.
    pub fn as_str(self) -> &'static str {
        use crate::consts as c;
        match self {
            Self::AwaitingPvcDataSourceRef => c::AWAITING_PVC_DATA_SOURCE_REF_REASON,
            Self::AwaitingPodSchedule => c::AWAITING_POD_SCHEDULE_REASON,
            Self::WaitingForSnapshot => c::WAITING_FOR_SNAPSHOT_REASON,
            Self::RepositoryNotReady => c::RESTORE_REPOSITORY_NOT_READY_REASON,
            Self::RepositorySuspended => c::REPOSITORY_SUSPENDED_REASON,
            Self::RestoreReferentMissing => c::RESTORE_REFERENT_MISSING_REASON,
            Self::SourceResolved => c::RESTORE_SOURCE_RESOLVED_REASON,
            Self::PopulatingPrimePvc => c::POPULATING_PRIME_PVC_REASON,
            Self::NoSnapshotContinue => c::NO_SNAPSHOT_CONTINUE_REASON,
            Self::RestoreSucceeded => c::RESTORE_POPULATED_REASON,
            Self::TargetAlreadyBound => c::RESTORE_TARGET_ALREADY_BOUND_REASON,
            Self::ClaimRecreated => c::RESTORE_CLAIM_RECREATED_REASON,
            Self::MoverJobFailed => c::MOVER_JOB_FAILED_REASON,
            Self::MoverPodWedged => c::MOVER_POD_WEDGED_REASON,
            Self::PopulateHijacked => c::POPULATE_HIJACKED_REASON,
            Self::SnapshotNotFound => c::RESTORE_SNAPSHOT_NOT_FOUND_REASON,
            Self::SourcePathAmbiguous => c::SOURCE_PATH_AMBIGUOUS_REASON,
            Self::LostRebind => c::LOST_REBIND_REASON,
            Self::AwaitingRepositoryRetry => c::AWAITING_REPOSITORY_RETRY_REASON,
            Self::RepositoryRetriesExhausted => c::REPOSITORY_RETRIES_EXHAUSTED_REASON,
        }
    }

    /// Parse a stored reason string; `None` for anything outside the vocabulary
    /// (a hand-edited status, or a newer operator's reason).
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|r| r.as_str() == s)
    }

    /// Whether this claim's leftover populate artifacts (prime PVC, mover `Job`,
    /// work-spec `ConfigMap`, earmarked PV) may be reaped. Exhaustive.
    ///
    /// `PopulateHijacked` is the one `false`. `fail_populate_hijacked` leaves the
    /// prime PVC standing because it holds HALF-WRITTEN data the admin may want
    /// to inspect, and what protects it today is the whole populator
    /// short-circuiting on `Failed` at [`phase_is_terminal_at_guard`](super::phase_is_terminal_at_guard). The fan-out
    /// has to relax that guard (a failed claim must not stop its siblings), so
    /// this predicate is where the protection lands instead — and the two must
    /// change together: C2 (#443) relaxes the guard in the same commit that gates
    /// `reap_claim_artifacts` on this.
    pub fn artifacts_reapable(self) -> bool {
        match self {
            Self::PopulateHijacked => false,
            Self::AwaitingPvcDataSourceRef
            | Self::AwaitingPodSchedule
            | Self::WaitingForSnapshot
            | Self::RepositoryNotReady
            | Self::RepositorySuspended
            | Self::RestoreReferentMissing
            | Self::SourceResolved
            | Self::PopulatingPrimePvc
            | Self::NoSnapshotContinue
            | Self::RestoreSucceeded
            | Self::TargetAlreadyBound
            | Self::ClaimRecreated
            | Self::MoverJobFailed
            | Self::MoverPodWedged
            | Self::SnapshotNotFound
            | Self::SourcePathAmbiguous
            | Self::LostRebind
            // A connect failure wrote nothing, and a mid-write one is only
            // retried when a re-run replaces what it left (see `DirtyTarget`).
            | Self::AwaitingRepositoryRetry
            | Self::RepositoryRetriesExhausted => true,
        }
    }
}

/// Whether a claim recorded with `reason` may have its populate artifacts
/// reaped. Pure, and FAIL-CLOSED (review wave 2, finding 7): a reason this
/// build cannot parse — absent (a half-written or hand-patched record) or an
/// unknown string (a NEWER operator's vocabulary, which may well be its own
/// "keep the prime" case) — is never reaped automatically. Deleting a
/// `prime-<uid>` PVC is irreversible, and there is no pre-#443 precedent to
/// lean on: on main a `Failed` populator never reached any reaper at all (it
/// was terminal at the reconcile guard), so "reap unless told otherwise" was
/// never the historical behavior. Such a prime is a human's to delete by hand
/// (documented in `docs/src/content/docs/troubleshooting.mdx`).
pub fn claim_artifacts_reapable(reason: Option<&str>) -> bool {
    match reason.and_then(ClaimReason::parse) {
        Some(r) => r.artifacts_reapable(),
        None => false,
    }
}
