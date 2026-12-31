//! Retrying a failed restore mover (#813): the retry budget, arming a direct
//! retry, and the per-path mover-failure handling.

use super::*;

/// Stop a populator claim that is waiting to retry but may not start another
/// attempt (see [`retry_budget_spent`]). `None` when it may continue. Only a
/// claim with no mover in flight is stopped: a running attempt finishes, and
/// its own failure is judged by [`mover_failure_disposition`].
pub(super) fn stop_spent_claim_retry(
    restore: &Restore,
    cc: &ClaimContext<'_>,
) -> Option<ClaimOutcome> {
    let retry = cc.prev.and_then(|p| p.retry.as_ref())?;
    let policy = kopiur_api::repository_outage_policy(restore.spec.policy.as_ref());
    if !claim_awaiting_launch(cc.prev)
        || !retry_budget_spent(Some(retry), policy, chrono::Utc::now())
    {
        return None;
    }
    let subject = format!("populator: claiming PVC `{}`", cc.consumer_name);
    let mut record = cc.record(
        RestoreClaimPhase::Failed,
        ClaimReason::RepositoryRetriesExhausted,
        repository_retries_exhausted_message(&subject, retry),
    );
    let mut retry = retry.clone();
    retry.next_attempt_at = None;
    record.retry = Some(retry);
    record.job = None;
    Some(ClaimOutcome {
        record,
        requeue: 600,
        event: None,
        after_patch: None,
    })
}

/// Stop a direct restore that is waiting to retry but may not start another
/// attempt (see [`retry_budget_spent`]). `None` when it may continue.
///
/// Decided on the cached copy and then confirmed on the LIVE object before
/// writing: a stale copy can still show a retry wait the restore has since
/// left (it may even have completed), and `Failed` must never be written over
/// that.
pub(super) async fn stop_spent_direct_retry(
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
) -> Result<Option<Action>> {
    let spent = |r: &Restore| {
        let status = r.status.as_ref();
        restore_awaiting_launch(status.and_then(|s| s.phase.as_ref()))
            && retry_budget_spent(
                status.and_then(|s| s.retry.as_ref()),
                kopiur_api::repository_outage_policy(r.spec.policy.as_ref()),
                chrono::Utc::now(),
            )
    };
    if !spent(restore) {
        return Ok(None);
    }
    let Some(live) = io::live_conditions_source(api, name, restore).await else {
        return Ok(Some(Action::requeue(std::time::Duration::from_secs(30))));
    };
    if !spent(&live) {
        return Ok(None);
    }
    let Some(mut retry) = live.status.as_ref().and_then(|s| s.retry.clone()) else {
        return Ok(None);
    };
    retry.next_attempt_at = None;
    let message = repository_retries_exhausted_message("restore", &retry);
    let mut status = restore_ready_status(
        &live,
        RestorePhase::Failed,
        crate::consts::REPOSITORY_RETRIES_EXHAUSTED_REASON,
        &message,
    );
    status["retry"] = serde_json::to_value(&retry)?;
    io::patch_status(api, name, status).await?;
    Ok(Some(Action::requeue(std::time::Duration::from_secs(600))))
}

/// Whether a restore's phase reads `Failed`. Pure + exhaustive.
fn restore_phase_is_failed(phase: Option<&RestorePhase>) -> bool {
    match phase {
        Some(RestorePhase::Failed) => true,
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Unknown(_),
        )
        | None => false,
    }
}

/// Whether a prime PVC that must be recreated is still there, deleting it if
/// nobody has yet. `true` means "not gone yet, come back".
///
/// Site-aware like every other populate teardown: in the operator namespace
/// the PVC is deleted only when it is this restore's, and by exact identity.
pub(super) async fn old_prime_still_present(
    ctx: &Context,
    scope: &ArtifactScope,
    prime_name: &str,
) -> Result<bool> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let pvc_api: Api<PersistentVolumeClaim> =
        Api::namespaced(ctx.client.clone(), scope.namespace());
    let Some(prime) = pvc_api.get_opt(prime_name).await? else {
        return Ok(false);
    };
    if !scope.owns(&prime.metadata) {
        // Not ours: `ensure_prime_pvc` reports the name conflict.
        return Ok(false);
    }
    if prime.metadata.deletion_timestamp.is_none() {
        io::delete_exact(&pvc_api, &prime.metadata).await?;
    }
    Ok(true)
}

/// Arm a direct restore for repository-outage retries as its mover Job is
/// launched: record `retry: { attempts: 0 }` unless a record already exists
/// (a relaunch after an earlier attempt keeps its count). Pure.
///
/// The record is the evidence that the Job was launched by a build that
/// retries; `direct_retry_eligibility` refuses a restore without it.
pub(super) fn arm_direct_retry(status: &mut serde_json::Value, live: &Restore) {
    if live.status.as_ref().is_some_and(|s| s.retry.is_some()) {
        return;
    }
    status["retry"] = serde_json::json!({ "attempts": 0 });
}

/// Decide what a DIRECT restore's failed mover means, and carry it out.
///
/// Returns `None` when the failure is final, so the caller keeps its existing
/// handling. The direct peer of [`claim_mover_failed`], sharing its decision
/// function; the differences are all about the target being the user's:
///
/// - It is never recreated. A target that may hold partial data a re-run would
///   keep (`skipExisting`, `overwriteFiles: false`), or a command that already
///   received part of a stream, makes the failure final.
/// - The mover stamps `phase: Failed` before its Job is terminal, and the Job
///   may still start another pod under `backoffLimit`. Nothing is decided until
///   the Job has finished: a later pod may yet succeed.
///
/// `observed` is the failed Job when the caller already looked at it; `None`
/// (the reconcile-entry guard) looks it up. `name` is the Restore's (status
/// writes); `job_name` its mover Job's, which differs for a Restore name over
/// 57 characters (#887, [`direct_restore_job_name`]).
pub(super) async fn direct_mover_failed(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    job_name: &str,
    observed: Option<FailedMoverJob>,
) -> Result<Option<Action>> {
    use k8s_openapi::api::batch::v1::Job;
    let from_guard = observed.is_none();
    let failed = match observed {
        Some(failed) => failed,
        None => {
            let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
            match job_api.get_opt(job_name).await? {
                None => FailedMoverJob {
                    job_uid: None,
                    pod_attempts: None,
                },
                Some(job) => match crate::snapshot::job_terminal_state(&job) {
                    // Still running: the owned-Job watch brings us back.
                    None => {
                        return Ok(Some(Action::requeue(std::time::Duration::from_secs(30))));
                    }
                    // The Job succeeded after the mover reported a failure:
                    // not an outage to retry. Leave it to the steady path.
                    Some(true) => return Ok(None),
                    Some(false) => FailedMoverJob {
                        job_uid: job.metadata.uid.clone(),
                        pod_attempts: job.status.as_ref().and_then(|s| s.failed),
                    },
                },
            }
        }
    };
    // Live read when the cached copy has no failure block: the mover PATCHes
    // it from inside the pod and the watch store can be behind.
    let Some(live) = io::live_conditions_source(api, name, restore).await else {
        return Ok(Some(Action::requeue(std::time::Duration::from_secs(30))));
    };
    let live_status = live.status.as_ref();
    // The entry guard acts on the CACHED phase. If the live object is no longer
    // `Failed`, an earlier pass already moved it on (to its retry wait, say)
    // and this pass is running on a stale copy: do nothing, and above all do
    // not fall through to the terminal path, which would write `Failed` back
    // over a live retry.
    if from_guard && !restore_phase_is_failed(live_status.and_then(|s| s.phase.as_ref())) {
        return Ok(Some(Action::requeue(std::time::Duration::from_secs(5))));
    }
    let prev_retry = live_status.and_then(|s| s.retry.as_ref());
    let disposition = mover_failure_disposition(
        ObservedFailure {
            failure: live_status.and_then(|s| s.failure.as_ref()),
            job_uid: failed.job_uid.as_deref(),
            pod_attempts: failed.pod_attempts,
        },
        direct_dirty_target(&restore.spec.target, restore.spec.options.as_ref()),
        kopiur_api::repository_outage_policy(restore.spec.policy.as_ref()),
        prev_retry,
        chrono::Utc::now(),
    );
    match disposition {
        MoverFailureDisposition::Terminal => Ok(None),
        MoverFailureDisposition::AlreadyCounted => {
            // Counted on an earlier pass; only the Job delete is owed. When the
            // restore is still `Failed` the count was the final one (retries
            // exhausted keep the Job as evidence): leave it to the steady path.
            match live_status.and_then(|s| s.phase.as_ref()) {
                Some(RestorePhase::Failed) => Ok(None),
                Some(
                    RestorePhase::Pending
                    | RestorePhase::Resolving
                    | RestorePhase::Restoring
                    | RestorePhase::Completed
                    | RestorePhase::Unknown(_),
                )
                | None => {
                    io::delete_mover_run(&ctx.client, namespace, job_name).await?;
                    Ok(Some(Action::requeue(std::time::Duration::from_secs(5))))
                }
            }
        }
        MoverFailureDisposition::Exhausted { retry } => {
            let message = repository_retries_exhausted_message("restore", &retry);
            let mut status = restore_ready_status(
                &live,
                RestorePhase::Failed,
                crate::consts::REPOSITORY_RETRIES_EXHAUSTED_REASON,
                &message,
            );
            status["retry"] = serde_json::to_value(&retry)?;
            io::patch_status(api, name, status).await?;
            Ok(Some(Action::requeue(std::time::Duration::from_secs(600))))
        }
        MoverFailureDisposition::Retry {
            retry,
            // Never set for a direct target: `DirtyTarget::Recreatable` is a
            // populator-only answer.
            recreate_target: _,
        } => {
            let repository = nudge_repository_after_outage(ctx, restore, namespace).await;
            let message = repository_retry_message("restore", &retry, repository.as_deref());
            let mut status = restore_ready_status(
                &live,
                RestorePhase::Pending,
                crate::consts::AWAITING_REPOSITORY_RETRY_REASON,
                &message,
            );
            status["retry"] = serde_json::to_value(&retry)?;
            // The mover's last words describe a Job about to be deleted; the
            // reason is kept in `retry.lastFailure`. The wait window reopens
            // when the next attempt launches.
            status["failure"] = serde_json::Value::Null;
            status["logTail"] = serde_json::Value::Null;
            // So does the time it ran: a waiting restore has not finished.
            status["timing"] = serde_json::Value::Null;
            status["waitStartedAt"] = serde_json::Value::Null;
            // Status FIRST: it records that this Job's failure was counted, so
            // a crash before the delete replays the delete instead of counting
            // the same failure again.
            io::patch_status(api, name, status).await?;
            io::delete_mover_run(&ctx.client, namespace, job_name).await?;
            ctx.metrics.inc_restore_repository_retries(namespace);
            tracing::warn!(%namespace, restore = %name, "{message}");
            io::publish_warning_event(
                ctx,
                restore,
                crate::consts::AWAITING_REPOSITORY_RETRY_REASON,
                crate::consts::RETRY_AFTER_REPOSITORY_OUTAGE_ACTION,
                &message,
            )
            .await;
            let wait = retry_wait(Some(&retry), chrono::Utc::now())
                .map_or(5, |w| w.as_secs().clamp(1, 600));
            Ok(Some(Action::requeue(std::time::Duration::from_secs(wait))))
        }
    }
}

/// What was observed about a claim's failed mover Job (owned, so it can cross
/// an await).
pub(super) struct FailedMoverJob {
    /// `metadata.uid` of the failed Job; `None` when it is already gone.
    pub(super) job_uid: Option<String>,
    /// How many of its pods failed; `None` when it is gone.
    pub(super) pod_attempts: Option<i32>,
}

/// Decide what a claim's failed mover means and build the outcome for every
/// case EXCEPT a final failure, which returns `None` so the caller keeps its
/// existing `MoverJobFailed` handling untouched.
///
/// The decision is the pure [`mover_failure_disposition`]; this only gathers
/// its inputs and carries out the result:
///
/// - **Retry**: the claim goes back to `Pending` under
///   `AwaitingRepositoryRetry`, its `job` is cleared (the next attempt creates
///   one), the failed Job is removed AFTER the status patch, and the repository
///   is asked to re-probe so a backend that still reads `Ready` is caught.
///   The prime PVC is kept unless it may hold data a re-run would not replace.
/// - **AlreadyCounted**: only the Job delete is owed.
/// - **Exhausted**: final, under `RepositoryRetriesExhausted`, with the Job and
///   prime kept as evidence like any other failed claim.
pub(super) async fn claim_mover_failed(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    cc: &ClaimContext<'_>,
    failed: &FailedMoverJob,
) -> Result<Option<ClaimOutcome>> {
    // The mover PATCHes its failure block from inside the pod, and the watch
    // store can be behind it. Reading "no block" off a stale copy would make an
    // outage look like a silent death and fail the claim for good.
    let live;
    let failure = match cc.prev.and_then(|p| p.failure.as_ref()) {
        Some(f) => Some(f),
        None => {
            live = io::live_conditions_source(api, &restore.name_any(), restore).await;
            live.as_ref()
                .and_then(|r| r.status.as_ref())
                .and_then(|s| s.claims.get(&cc.consumer_name))
                .and_then(|c| c.failure.as_ref())
        }
    };
    let observed = ObservedFailure {
        failure,
        job_uid: failed.job_uid.as_deref(),
        pod_attempts: failed.pod_attempts,
    };
    let prev_retry = cc.prev.and_then(|p| p.retry.as_ref());
    let subject = format!("populator: claiming PVC `{}`", cc.consumer_name);
    let disposition = mover_failure_disposition(
        observed,
        populator_dirty_target(restore.spec.options.as_ref()),
        kopiur_api::repository_outage_policy(restore.spec.policy.as_ref()),
        prev_retry,
        chrono::Utc::now(),
    );
    Ok(match disposition {
        MoverFailureDisposition::Terminal => None,
        MoverFailureDisposition::Retry {
            retry,
            recreate_target,
        } => {
            let repository = nudge_repository_after_outage(ctx, restore, namespace).await;
            let message = repository_retry_message(&subject, &retry, repository.as_deref());
            let requeue = retry_wait(Some(&retry), chrono::Utc::now())
                .map_or(5, |w| w.as_secs().clamp(1, 600));
            let mut record = cc.record(
                RestoreClaimPhase::Pending,
                ClaimReason::AwaitingRepositoryRetry,
                message.clone(),
            );
            record.retry = Some(retry);
            record.job = None;
            record.pvc_prime = (!recreate_target).then(|| cc.prime_name.clone());
            // The window reopens when the next attempt launches.
            record.wait_started_at = None;
            ctx.metrics.inc_restore_repository_retries(namespace);
            Some(ClaimOutcome {
                record,
                requeue,
                event: Some(ClaimEvent {
                    reason: crate::consts::AWAITING_REPOSITORY_RETRY_REASON,
                    action: crate::consts::RETRY_AFTER_REPOSITORY_OUTAGE_ACTION,
                    message,
                }),
                after_patch: Some(PostPatchFinalize::ReapFailedRun {
                    job: cc.job_name.clone(),
                    prime: recreate_target.then(|| cc.prime_name.clone()),
                }),
            })
        }
        MoverFailureDisposition::AlreadyCounted => {
            let message = match prev_retry {
                Some(retry) => carried_retry_message(
                    cc.prev,
                    &subject,
                    retry,
                    restore.spec.repository.as_ref().map(|r| r.name.as_str()),
                ),
                None => subject,
            };
            let mut record = cc.record(
                RestoreClaimPhase::Pending,
                ClaimReason::AwaitingRepositoryRetry,
                message,
            );
            record.job = None;
            Some(ClaimOutcome {
                record,
                requeue: 5,
                event: None,
                after_patch: Some(PostPatchFinalize::ReapFailedRun {
                    job: cc.job_name.clone(),
                    prime: None,
                }),
            })
        }
        MoverFailureDisposition::Exhausted { retry } => {
            let message = repository_retries_exhausted_message(&subject, &retry);
            let mut record = cc.record(
                RestoreClaimPhase::Failed,
                ClaimReason::RepositoryRetriesExhausted,
                message,
            );
            record.retry = Some(retry);
            record.pvc_prime = Some(cc.prime_name.clone());
            record.job = Some(cc.job_name.clone());
            Some(ClaimOutcome {
                record,
                requeue: 600,
                event: None,
                after_patch: None,
            })
        }
    })
}

/// Ask the restore's repository to re-probe after a mover could not reach it,
/// and return the repository's name for the status message. Best-effort: the
/// nudge is rate-limited and skips a repository that is already not `Ready`,
/// and a failure to send it never fails the reconcile.
///
/// Without it a backend that went away keeps reading `Ready` until its next
/// scheduled probe, and every retry in that window fails again.
async fn nudge_repository_after_outage(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
) -> Option<String> {
    let lookup = restore_repository_ref(ctx, restore, namespace).await.ok()?;
    match lookup {
        RepoRefLookup::Derived(rref, base_ns) => {
            if let Err(e) =
                io::request_repository_reverify(&ctx.client, &rref, &base_ns, chrono::Utc::now())
                    .await
            {
                tracing::debug!(error = %e, repository = %rref.name, "could not request a repository re-probe");
            }
            Some(rref.name)
        }
        RepoRefLookup::SnapshotRowMissing
        | RepoRefLookup::ReferentMissing { .. }
        | RepoRefLookup::NotDerivable => None,
    }
}
