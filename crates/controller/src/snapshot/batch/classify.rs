//! Batch Job classification — the dispatcher's pure decision layer (M5a): the
//! Job's distilled state, each member's disposition against it, and which
//! finished Jobs to reap.

use std::collections::HashSet;
use std::time::Duration;

// --- Batch Job classification (the dispatcher's pure decision layer, M5a) ---

/// The terminal (or not) state of a batch delete Job, distilled from its
/// Kubernetes `status` by [`crate::snapshot::batch_job_view`].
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
/// went terminal (for the failed-Job reap age). Built by [`crate::snapshot::batch_job_view`]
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
/// its finalizer and drain) — the no-overlap exclusion set for [`fireable_members`](super::fireable_members).
///
/// Excluding SUCCEEDED-covered members too (not only LIVE) is load-bearing: such a
/// member is STILL "pending" to [`pending_members`](super::pending_members) (its finalizer is present) even
/// though its kopia snapshot is already gone, so without this exclusion a fresh wave
/// fired before it drains would RE-ENROLL it. That re-enrollment is a wasteful
/// idempotent re-delete in the small case, and — once [`MAX_BATCH_MEMBERS`](super::MAX_BATCH_MEMBERS) truncates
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
/// [`deletion_requeue`](super::deletion_requeue)`(`[`DeletionRequeue::JobFailed`](super::DeletionRequeue::JobFailed)`)`.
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
