//! #813: retrying a restore after a repository outage — classifying a mover
//! failure, the backoff / budget, and the retry eligibility of a failed claim or a
//! direct restore.

use kopiur_api::{Restore, RestoreClaimPhase, RestoreClaimStatus, RestorePhase};

use super::{ClaimReason, DirtyTarget, direct_dirty_target};

/// The delay before retry number `attempt` (1-based): `initial`, doubling per
/// attempt, capped at `max`. Pure and saturating, so a huge attempt count
/// cannot overflow.
pub(in crate::restore) fn retry_backoff(
    attempt: u32,
    initial: std::time::Duration,
    max: std::time::Duration,
) -> std::time::Duration {
    let doublings = attempt.saturating_sub(1).min(63);
    let secs = initial
        .as_secs()
        .max(1)
        .saturating_mul(1u64.checked_shl(doublings).unwrap_or(u64::MAX));
    std::time::Duration::from_secs(secs.min(max.as_secs().max(1)))
}

/// What the controller observed about ONE failed mover Job.
#[derive(Debug, Clone, Copy)]
pub(in crate::restore) struct ObservedFailure<'a> {
    /// The mover's own failure block, if it reported one.
    pub failure: Option<&'a kopiur_api::common::FailureBlock>,
    /// `metadata.uid` of the failed Job; `None` when the Job is already gone.
    pub job_uid: Option<&'a str>,
    /// How many of the Job's pods failed (`status.failed`); `None` when the Job
    /// is gone. More than one means a later pod may have got further than the
    /// one whose failure block is on record.
    pub pod_attempts: Option<i32>,
}

/// What to do about a failed restore mover. Exhaustive: match it without a `_`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::restore) enum MoverFailureDisposition {
    /// Not a repository outage, retries are off, or a retry would not be safe:
    /// the failure is final, exactly as before #813.
    Terminal,
    /// A repository outage, but `repositoryRetry.maxAttempts` or `.within` was
    /// reached. Final, under its own reason.
    Exhausted {
        /// The retry record to store, with this failure counted.
        retry: kopiur_api::RestoreRetryStatus,
    },
    /// Run again later.
    Retry {
        /// The retry record to store, with this failure counted.
        retry: kopiur_api::RestoreRetryStatus,
        /// Delete the target before the next run (a populator prime that may
        /// hold partial data a re-run would not replace).
        recreate_target: bool,
    },
    /// This Job's failure is already in `attempts`; only its delete is owed.
    AlreadyCounted,
}

/// Decide what to do about a failed restore mover. Pure.
///
/// The rules, in order:
///
/// 1. A Job already counted is never counted again (a delete that has not
///    landed yet, or a controller restart between the status write and the
///    delete).
/// 2. Only a repository-unreachable failure is retried. No failure block at
///    all is NOT one: the mover saying nothing is not evidence of an outage.
/// 3. "Nothing was written" is believed only for a pre-write failure of a Job
///    whose single pod failed. The mover never clears its failure block, so
///    under `backoffLimit` a connect failure from the first pod can stand
///    while a later pod wrote and then died. Anything else may have left
///    partial data, and [`DirtyTarget`] decides.
/// 4. `repositoryRetry.maxAttempts` and `.within` bound the retries.
pub(in crate::restore) fn mover_failure_disposition(
    observed: ObservedFailure<'_>,
    dirty: DirtyTarget,
    policy: kopiur_api::RepositoryOutagePolicy,
    prev: Option<&kopiur_api::RestoreRetryStatus>,
    now: chrono::DateTime<chrono::Utc>,
) -> MoverFailureDisposition {
    use crate::failure::FailureShape;
    if let (Some(uid), Some(counted)) = (
        observed.job_uid,
        prev.and_then(|p| p.counted_job_uid.as_deref()),
    ) && uid == counted
    {
        return MoverFailureDisposition::AlreadyCounted;
    }
    let maybe_written = match crate::failure::failure_shape(observed.failure) {
        FailureShape::RepositoryUnreachable => observed.pod_attempts.is_none_or(|n| n > 1),
        FailureShape::RepositoryLostMidWrite => true,
        FailureShape::NoEvidence | FailureShape::RepositoryOther | FailureShape::Other => {
            return MoverFailureDisposition::Terminal;
        }
    };
    let limits = match policy {
        kopiur_api::RepositoryOutagePolicy::Fail => return MoverFailureDisposition::Terminal,
        kopiur_api::RepositoryOutagePolicy::Retry(limits) => limits,
    };
    let recreate_target = match (maybe_written, dirty) {
        (false, DirtyTarget::Rerunnable | DirtyTarget::Recreatable | DirtyTarget::Unsafe) => false,
        (true, DirtyTarget::Rerunnable) => false,
        (true, DirtyTarget::Recreatable) => true,
        (true, DirtyTarget::Unsafe) => return MoverFailureDisposition::Terminal,
    };
    let attempts = prev.map_or(0, |p| p.attempts).saturating_add(1);
    let first_failed_at = prev
        .and_then(|p| p.first_failed_at.clone())
        .unwrap_or_else(|| now.to_rfc3339());
    let mut retry = kopiur_api::RestoreRetryStatus {
        attempts,
        first_failed_at: Some(first_failed_at.clone()),
        next_attempt_at: None,
        counted_job_uid: observed.job_uid.map(str::to_string),
        last_failure: retry_failure(observed.failure),
    };
    let out_of_attempts = limits.max_attempts.is_some_and(|max| attempts >= max);
    let out_of_time = limits.within.is_some_and(|within| {
        chrono::DateTime::parse_from_rfc3339(&first_failed_at)
            .is_ok_and(|first| (now - first.to_utc()).num_seconds() > within.as_secs() as i64)
    });
    if out_of_attempts || out_of_time {
        return MoverFailureDisposition::Exhausted { retry };
    }
    let delay = retry_backoff(attempts, limits.initial, limits.max);
    retry.next_attempt_at =
        Some((now + chrono::Duration::seconds(delay.as_secs() as i64)).to_rfc3339());
    MoverFailureDisposition::Retry {
        retry,
        recreate_target,
    }
}

/// The controller's own copy of why an attempt failed. The mover's failure
/// block and its Job are both removed before the next attempt, so this is what
/// is left to read. Pure.
pub(in crate::restore) fn retry_failure(
    failure: Option<&kopiur_api::common::FailureBlock>,
) -> Option<kopiur_api::RetryFailure> {
    let f = failure?;
    Some(kopiur_api::RetryFailure {
        class: f.kopia_error_class.clone(),
        op: f.op.clone(),
        message: kopiur_kopia::KopiaErrorClass::from_label(&f.kopia_error_class)
            .summary()
            .to_string(),
    })
}

/// How long until the next attempt may start; `None` when it may start now
/// (no retry pending, the time has come, or the stamp is unreadable). Pure.
pub(in crate::restore) fn retry_wait(
    retry: Option<&kopiur_api::RestoreRetryStatus>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<std::time::Duration> {
    let next = retry?.next_attempt_at.as_deref()?;
    let next = chrono::DateTime::parse_from_rfc3339(next).ok()?.to_utc();
    let secs = (next - now).num_seconds();
    (secs > 0).then(|| std::time::Duration::from_secs(secs as u64))
}

/// Whether a claim recorded `Failed` should be driven again because its
/// failure was a repository outage. Pure.
///
/// This is what heals a claim that failed BEFORE the upgrade to a build with
/// retries, and it is deliberately narrow, because the mover never clears its
/// failure block:
///
/// - Only [`ClaimReason::MoverJobFailed`] qualifies. A `PopulateHijacked`
///   claim can carry a stale `RepositoryUnavailable` block from an earlier
///   pod, and its prime PVC holds half-written data that must survive; a
///   reason this build cannot parse is never re-driven either.
/// - The stored block must itself be a repository outage.
/// - The policy must allow another attempt.
pub(in crate::restore) fn failed_claim_retryable(
    record: &RestoreClaimStatus,
    policy: kopiur_api::RepositoryOutagePolicy,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    use crate::failure::FailureShape;
    match record.phase.as_ref() {
        Some(RestoreClaimPhase::Failed) => {}
        Some(
            RestoreClaimPhase::Pending
            | RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Unknown(_),
        )
        | None => return false,
    }
    match record.reason.as_deref().and_then(ClaimReason::parse) {
        Some(ClaimReason::MoverJobFailed) => {}
        Some(
            ClaimReason::AwaitingPvcDataSourceRef
            | ClaimReason::AwaitingPodSchedule
            | ClaimReason::WaitingForSnapshot
            | ClaimReason::RepositoryNotReady
            | ClaimReason::RepositorySuspended
            | ClaimReason::RestoreReferentMissing
            | ClaimReason::SourceResolved
            | ClaimReason::PopulatingPrimePvc
            | ClaimReason::NoSnapshotContinue
            | ClaimReason::RestoreSucceeded
            | ClaimReason::TargetAlreadyBound
            | ClaimReason::ClaimRecreated
            | ClaimReason::MoverPodWedged
            | ClaimReason::PopulateHijacked
            | ClaimReason::SnapshotNotFound
            | ClaimReason::SourcePathAmbiguous
            | ClaimReason::LostRebind
            | ClaimReason::AwaitingRepositoryRetry
            | ClaimReason::RepositoryRetriesExhausted,
        )
        | None => return false,
    }
    match crate::failure::failure_shape(record.failure.as_ref()) {
        FailureShape::RepositoryUnreachable | FailureShape::RepositoryLostMidWrite => {}
        FailureShape::NoEvidence | FailureShape::RepositoryOther | FailureShape::Other => {
            return false;
        }
    }
    // A populator prime can always be recreated, and the Job's uid and pod
    // count are not known here: ask the same decision function the driver
    // uses, with the most cautious reading of both.
    let observed = ObservedFailure {
        failure: record.failure.as_ref(),
        job_uid: None,
        pod_attempts: None,
    };
    match mover_failure_disposition(
        observed,
        DirtyTarget::Recreatable,
        policy,
        record.retry.as_ref(),
        now,
    ) {
        MoverFailureDisposition::Retry { .. } => true,
        MoverFailureDisposition::Terminal
        | MoverFailureDisposition::Exhausted { .. }
        | MoverFailureDisposition::AlreadyCounted => false,
    }
}

/// The status message for a restore waiting to run again after a repository
/// outage. Pure. Byte-stable between attempts (it embeds the attempt number and
/// an absolute time, never a countdown), so it does not churn status.
pub(in crate::restore) fn repository_retry_message(
    subject: &str,
    retry: &kopiur_api::RestoreRetryStatus,
    repository: Option<&str>,
) -> String {
    let why = retry
        .last_failure
        .as_ref()
        .map(|f| f.message.as_str())
        .filter(|m| !m.is_empty())
        .unwrap_or("the repository could not be reached");
    let when = retry
        .next_attempt_at
        .as_deref()
        .unwrap_or("the next reconcile");
    let fix = match repository {
        Some(name) => format!("check Repository `{name}`"),
        None => "check the repository".to_string(),
    };
    format!(
        "{subject}: attempt {} failed: {why}; retrying at {when}. Fix: {fix}.",
        retry.attempts
    )
}

/// The status message for a restore that stopped retrying. Pure.
pub(in crate::restore) fn repository_retries_exhausted_message(
    subject: &str,
    retry: &kopiur_api::RestoreRetryStatus,
) -> String {
    format!(
        "{subject}: gave up after {} failed attempt(s) to reach the repository \
         (policy.repositoryRetry). Fix: restore repository access, then re-create it to retry.",
        retry.attempts
    )
}

/// Whether a `Failed` direct restore may still be retried after a repository
/// outage. Exhaustive: match it without a `_` arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::restore) enum RetryEligibility {
    /// Look at the mover Job and decide (the Job has the final say).
    Eligible,
    /// The failure is final.
    NotEligible,
}

/// Whether the reconcile-entry guard should look at a `Failed` direct restore
/// again instead of treating it as settled. Pure.
///
/// - **Armed only.** `status.retry` is written when a mover Job is launched by
///   a build that has retries. A restore that failed BEFORE the upgrade has no
///   such record and is never re-run: its target PVC may hold newer data by now.
/// - Not a failure this operator declared final for another reason
///   (`MoverPodWedged`, or retries already exhausted).
/// - The mover's failure block reads as a repository outage and retries are
///   on. That includes an outage that just used up the last attempt: the
///   driver is what records it as exhausted. This is the optimistic reading
///   (one pod, uid not yet known); the driver repeats the decision against the
///   live Job.
pub(in crate::restore) fn direct_retry_eligibility(
    restore: &Restore,
    now: chrono::DateTime<chrono::Utc>,
) -> RetryEligibility {
    let Some(status) = restore.status.as_ref() else {
        return RetryEligibility::NotEligible;
    };
    let Some(retry) = status.retry.as_ref() else {
        return RetryEligibility::NotEligible;
    };
    match status.phase.as_ref() {
        Some(RestorePhase::Failed) => {}
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Unknown(_),
        )
        | None => return RetryEligibility::NotEligible,
    }
    let final_reason = status.conditions.iter().any(|c| {
        c.type_ == crate::consts::READY_CONDITION
            && (c.reason == crate::consts::MOVER_POD_WEDGED_REASON
                || c.reason == crate::consts::MOVER_JOB_REJECTED_REASON
                || c.reason == crate::consts::MOVER_LAUNCH_REJECTED_REASON
                || c.reason == crate::consts::REPOSITORY_RETRIES_EXHAUSTED_REASON)
    });
    if final_reason {
        return RetryEligibility::NotEligible;
    }
    let observed = ObservedFailure {
        failure: status.failure.as_ref(),
        job_uid: None,
        pod_attempts: Some(1),
    };
    match mover_failure_disposition(
        observed,
        direct_dirty_target(&restore.spec.target, restore.spec.options.as_ref()),
        kopiur_api::repository_outage_policy(restore.spec.policy.as_ref()),
        Some(retry),
        now,
    ) {
        // `Exhausted` goes to the driver too: it is the driver that records
        // the restore as `RepositoryRetriesExhausted`, after which the reason
        // check above keeps it out for good.
        MoverFailureDisposition::Retry { .. } | MoverFailureDisposition::Exhausted { .. } => {
            RetryEligibility::Eligible
        }
        MoverFailureDisposition::Terminal | MoverFailureDisposition::AlreadyCounted => {
            RetryEligibility::NotEligible
        }
    }
}

/// Whether a restore that is waiting to run again after a repository outage may
/// still start another attempt. `false` once `repositoryRetry.within` has
/// passed, `maxAttempts` is reached, or retries were turned off. Pure.
///
/// [`mover_failure_disposition`] decides this when a mover FAILS. This is the
/// same budget checked BEFORE an attempt starts, and while waiting for one: a
/// restore that failed once with `within: 6h` and then waited through a
/// day-long outage must not write into its target when the repository returns.
///
/// Only a record with a counted failure has a budget to spend; the
/// `attempts: 0` record written at launch never stops anything.
pub(in crate::restore) fn retry_budget_spent(
    retry: Option<&kopiur_api::RestoreRetryStatus>,
    policy: kopiur_api::RepositoryOutagePolicy,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(retry) = retry.filter(|r| r.attempts > 0) else {
        return false;
    };
    let limits = match policy {
        kopiur_api::RepositoryOutagePolicy::Fail => return true,
        kopiur_api::RepositoryOutagePolicy::Retry(limits) => limits,
    };
    let out_of_attempts = limits.max_attempts.is_some_and(|max| retry.attempts >= max);
    let out_of_time = limits.within.is_some_and(|within| {
        retry
            .first_failed_at
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .is_some_and(|first| (now - first.to_utc()).num_seconds() > within.as_secs() as i64)
    });
    out_of_attempts || out_of_time
}
