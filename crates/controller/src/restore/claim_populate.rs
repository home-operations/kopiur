//! The populate step of one claim: resolve its source, ensure its prime PVC and
//! dispatch its restore mover.

use super::*;

/// Populate one unbound claim: resolve its own source, wait for a scheduling
/// hint if its class binds late, provision its prime PVC, run its mover, and
/// hand the volume over.
pub(super) async fn claim_populate(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    cc: &ClaimContext<'_>,
    cache: &mut PassCache,
) -> Result<ClaimOutcome> {
    // #813: a claim waiting to run again whose retry budget ran out stops
    // before anything else, the repository hold included, so it is recorded as
    // soon as the deadline passes and never launches afterwards.
    if let Some(outcome) = stop_spent_claim_retry(restore, cc) {
        return Ok(outcome);
    }

    // PR #706 review: a suspended repository holds each claim's FIRST launch.
    // The Restore-level gate cannot — once any sibling launched, the aggregate
    // phase is past it — so without this a new claimant reached its mover
    // against a paused repository. Parked BEFORE resolution and before any
    // window anchor is stamped: a fresh claim's window opens only once it can
    // proceed, and an open one is paused by `wait_pause_patch`. A claim whose
    // Job exists, or that is past its mover, runs on.
    //
    // #813: the same hold applies while the repository is not `Ready`. A new
    // claim on an already-used populator used to launch a mover that could only
    // fail at `kopia repository connect`.
    if let Some(hold) = cache.repository_hold.as_deref()
        && claim_awaiting_launch(cc.prev)
    {
        let (reason, message) = claim_repository_hold(hold, &cc.consumer_name);
        return Ok(ClaimOutcome {
            record: cc.record(RestoreClaimPhase::Pending, reason, message),
            requeue: 15,
            event: None,
            after_patch: None,
        });
    }

    // #813: a claim recorded `Failed` reaches here only when `claim_drive`
    // judged its failure a repository outage worth retrying. Move it to its
    // retry wait WITHOUT touching the mover: the failed Job is still standing
    // under the name the next attempt needs, and launching straight away would
    // skip both the backoff and the repository hold above.
    if claim_recorded_failed(cc.prev) {
        let scope = ArtifactScope::of(restore, namespace);
        let job_api: Api<k8s_openapi::api::batch::v1::Job> =
            Api::namespaced(ctx.client.clone(), scope.namespace());
        let job = job_api
            .get_opt(&cc.job_name)
            .await?
            .filter(|job| scope.owns(&job.metadata));
        let failed = FailedMoverJob {
            job_uid: job.as_ref().and_then(|j| j.metadata.uid.clone()),
            pod_attempts: job
                .as_ref()
                .and_then(|j| j.status.as_ref())
                .and_then(|s| s.failed),
        };
        return Ok(
            match claim_mover_failed(ctx, restore, api, namespace, cc, &failed).await? {
                Some(outcome) => outcome,
                // No longer retryable on a closer look (the live Job says
                // otherwise): leave the record exactly as it stands.
                None => ClaimOutcome {
                    record: cc.prev.cloned().unwrap_or_default(),
                    requeue: 600,
                    event: None,
                    after_patch: None,
                },
            },
        );
    }
    // Waiting out the backoff before the next attempt. The record is carried
    // as it stands, so nothing is written until the time comes.
    if let Some(retry) = cc.prev.and_then(|p| p.retry.as_ref())
        && let Some(wait) = retry_wait(Some(retry), chrono::Utc::now())
    {
        let mut record = cc.record(
            RestoreClaimPhase::Pending,
            ClaimReason::AwaitingRepositoryRetry,
            carried_retry_message(
                cc.prev,
                &format!("populator: claiming PVC `{}`", cc.consumer_name),
                retry,
                restore.spec.repository.as_ref().map(|r| r.name.as_str()),
            ),
        );
        record.job = None;
        return Ok(ClaimOutcome {
            record,
            // The whole remaining wait, not a short poll: every fan-out pass
            // costs a cluster-wide PersistentVolume LIST.
            requeue: wait.as_secs().clamp(1, 600),
            event: None,
            after_patch: None,
        });
    }

    let mut resolved_pin = cc.prev.and_then(|p| p.resolved.clone());
    let mut source_path = cc.prev.and_then(|p| p.source_path.clone());
    let wait_started_at = cc
        .prev
        .and_then(|p| p.wait_started_at.clone())
        .or_else(|| Some(chrono::Utc::now().to_rfc3339()));

    let selection = match resolve_claim_source(
        ctx,
        restore,
        namespace,
        cc,
        cache,
        &mut resolved_pin,
        &mut source_path,
    )
    .await?
    {
        ClaimResolution::Parked(outcome) => {
            let mut outcome = *outcome;
            outcome.record.resolved = resolved_pin;
            outcome.record.source_path = source_path;
            outcome.record.wait_started_at = wait_started_at;
            return Ok(outcome);
        }
        ClaimResolution::Restore(sel) => Some(*sel),
        ClaimResolution::EmptyVolume => None,
    };

    // WaitForFirstConsumer, PER CLAIM (#443): before the fan-out one
    // unscheduled claimant parked the WHOLE Restore. A late-binding class only
    // provisions once a pod schedules the claim (the `selected-node` annotation
    // appears); the prime PVC is pinned to that node so its PV lands where the
    // workload will run. Siblings on an `Immediate` class — or already
    // scheduled — proceed regardless.
    let selected_node = cc
        .consumer
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(SELECTED_NODE_ANNOTATION).cloned());
    // The exception is a claim the operator created for `target.pvc`: nothing
    // schedules it before the restore, exactly as with a direct restore, so
    // the mover pod is the prime's first consumer and decides the node. With
    // no mover to run (an empty volume) nothing would, so that case waits.
    let mover_schedules_prime =
        selection.is_some() && is_handover_claim(&restore.spec.target, &cc.consumer_name);
    if selected_node.is_none()
        && !mover_schedules_prime
        && cache.storage_class_is_wffc(ctx, cc.consumer).await?
    {
        let mut record = cc.record(
            RestoreClaimPhase::Pending,
            ClaimReason::AwaitingPodSchedule,
            format!(
                "populator: waiting for a pod that uses claiming PVC `{}` to be scheduled \
                 (its StorageClass is WaitForFirstConsumer)",
                cc.consumer_name
            ),
        );
        record.resolved = resolved_pin;
        record.source_path = source_path;
        record.wait_started_at = wait_started_at;
        return Ok(ClaimOutcome {
            record,
            requeue: 15,
            event: None,
            after_patch: None,
        });
    }

    // #813: the last attempt may have left partial data a re-run would keep,
    // so its prime must be gone before a new one is provisioned. The delete was
    // issued after the status patch; this is what holds the next attempt until
    // it has really landed, however that delete went.
    if prime_recreate_pending(cc.prev)
        && old_prime_still_present(ctx, &ArtifactScope::of(restore, namespace), &cc.prime_name)
            .await?
    {
        let mut record = cc.record(
            RestoreClaimPhase::Pending,
            ClaimReason::AwaitingRepositoryRetry,
            format!(
                "populator: claiming PVC `{}`: waiting for prime PVC `{}` to be deleted before \
                 the next attempt (it may hold partial data)",
                cc.consumer_name, cc.prime_name
            ),
        );
        record.job = None;
        record.resolved = resolved_pin;
        record.source_path = source_path;
        return Ok(ClaimOutcome {
            record,
            requeue: 5,
            event: None,
            after_patch: None,
        });
    }

    ensure_prime_pvc(
        ctx,
        restore,
        namespace,
        &cc.prime_name,
        cc.consumer,
        selected_node.as_deref(),
    )
    .await?;

    // Whether a mover of ours is still writing the prime: set on the arm that
    // observes it, never re-derived by comparing the phase we just wrote (which
    // would silently stop matching the day a new claim phase is added).
    let mut mover_in_flight = false;
    let mut record = if let Some(selection) = selection.as_ref() {
        let dispatch = RestoreDispatch {
            // The populator always writes into the prime PVC it just provisioned;
            // `target.streamExec` never routes here (it is a DirectTarget).
            destination: RestoreDestination::Pvc(&cc.prime_name),
            source_target: Some(kopiur_api::snapshot::PvcTargetRef {
                namespace: namespace.to_string(),
                name: cc.consumer_name.clone(),
            }),
            claim_key: Some(&cc.consumer_name),
            job_reuse: cc.job_reuse,
            site: io::RestoreSite::pinned(restore.status.as_ref()),
            pinned: resolved_pin.as_ref(),
        };
        match run_restore_mover(
            ctx,
            restore,
            api,
            namespace,
            &cc.job_name,
            selection,
            &dispatch,
        )
        .await?
        {
            MoverOutcome::Running { .. } => {
                mover_in_flight = true;
                cc.record(
                RestoreClaimPhase::Populating,
                ClaimReason::PopulatingPrimePvc,
                format!(
                    "populator: restoring the snapshot into prime PVC `{}` for claiming PVC `{}`",
                    cc.prime_name, cc.consumer_name
                ),
                )
            }
            MoverOutcome::Failed {
                job_uid,
                pod_attempts,
            } => {
                // #813: a repository outage is not final. Everything else is.
                let failed = FailedMoverJob {
                    job_uid,
                    pod_attempts,
                };
                if let Some(mut outcome) =
                    claim_mover_failed(ctx, restore, api, namespace, cc, &failed).await?
                {
                    outcome.record.resolved = resolved_pin;
                    outcome.record.source_path = source_path;
                    return Ok(outcome);
                }
                let message = format!(
                    "populator mover Job `{}` failed. Fix: check the Job's pod logs, then \
                     re-create claiming PVC `{}` to retry",
                    cc.job_name, cc.consumer_name
                );
                // Wave 2, finding 3c: the in-Job `onMissingSnapshot: Fail` is
                // the deferred SnapshotNotFound, visible here only through the
                // mover's failure block — when the path was derived, say so.
                let message =
                    if mover_reported_no_snapshot(cc.prev.and_then(|p| p.failure.as_ref())) {
                        let path = derived_path_for_hint(ctx, restore, source_path.as_deref());
                        with_derived_source_path_hint(
                            message,
                            &restore.spec.source,
                            path.await.as_deref(),
                        )
                    } else {
                        message
                    };
                let mut record = cc.record(
                    RestoreClaimPhase::Failed,
                    ClaimReason::MoverJobFailed,
                    message,
                );
                record.pvc_prime = Some(cc.prime_name.clone());
                record.job = Some(cc.job_name.clone());
                record.resolved = resolved_pin;
                record.source_path = source_path;
                record.wait_started_at = wait_started_at;
                return Ok(ClaimOutcome {
                    record,
                    requeue: 120,
                    event: None,
                    after_patch: None,
                });
            }
            MoverOutcome::Wedged { message } => {
                let mut record = cc.record(
                    RestoreClaimPhase::Failed,
                    ClaimReason::MoverPodWedged,
                    message,
                );
                record.pvc_prime = Some(cc.prime_name.clone());
                // Name the Job explicitly: on the FIRST pass that observes the
                // wedge there is no prior record to carry it forward from, and
                // the whole point of the record is to say which pod is stuck.
                record.job = Some(cc.job_name.clone());
                record.resolved = resolved_pin;
                record.source_path = source_path;
                record.wait_started_at = wait_started_at;
                return Ok(ClaimOutcome {
                    record,
                    requeue: 120,
                    event: None,
                    after_patch: None,
                });
            }
            // Mover done: fall through to the rebind.
            MoverOutcome::Succeeded { .. } => cc.record(
                RestoreClaimPhase::Rebinding,
                ClaimReason::PopulatingPrimePvc,
                format!(
                    "populator: the restore mover finished; handing the volume to claiming PVC \
                     `{}`",
                    cc.consumer_name
                ),
            ),
        }
    } else {
        // Deploy-or-restore: no mover. The empty prime IS the result.
        cc.record(
            RestoreClaimPhase::Populating,
            ClaimReason::NoSnapshotContinue,
            with_derived_source_path_hint(
                format!(
                    "populator: no snapshot found; provisioning an empty volume for claiming PVC \
                     `{}` (deploy-or-restore)",
                    cc.consumer_name
                ),
                &restore.spec.source,
                derived_path_for_hint(ctx, restore, cc.prev.and_then(|p| p.source_path.as_deref()))
                    .await
                    .as_deref(),
            ),
        )
    };
    record.pvc_prime = Some(cc.prime_name.clone());
    record.job = selection.is_some().then(|| cc.job_name.clone());
    record.resolved = resolved_pin;
    record.source_path = source_path;
    record.wait_started_at = wait_started_at;

    // Still populating: leave the rebind for the pass that observes the mover go
    // terminal.
    if mover_in_flight {
        return Ok(ClaimOutcome {
            record,
            requeue: 15,
            event: None,
            after_patch: None,
        });
    }
    // `false` while the prime's PV hasn't been provisioned yet — come back soon.
    let issued = rebind_prime_to_consumer(
        ctx,
        &ArtifactScope::of(restore, namespace),
        namespace,
        &cc.prime_name,
        &cc.consumer_name,
        &cc.uid,
    )
    .await?;
    if issued {
        record.phase = Some(RestoreClaimPhase::Rebinding);
    }
    Ok(ClaimOutcome {
        record,
        requeue: 5,
        event: None,
        after_patch: None,
    })
}
