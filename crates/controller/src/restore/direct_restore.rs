//! The direct-restore mover lifecycle: dispatch, the phase transitions on its
//! outcome, terminal success status, and the steady terminal pass.

use super::*;

/// Terminal-success status for a DIRECT restore, branching on the pinned
/// `resolution`. The mover pins `Snapshot` (real restore) or `NoSnapshot` (a
/// deferred `Continue` that found nothing and left the target empty) BEFORE the
/// Job goes terminal, so the controller can stamp an accurate message:
/// - `Snapshot` → `RestoreSucceeded`, "data was written";
/// - `NoSnapshot` → self-describing `Resolved=True NoSnapshotContinue` + empty-volume message;
/// - unknown (best-effort pin AND terminal PATCH both lost) → a NEUTRAL message
///   that never falsely claims data was written. Mirrors the populator finalize.
pub(super) fn restore_success_status(
    restore: &Restore,
    resolved: Option<&kopiur_api::restore::ResolvedRestore>,
) -> serde_json::Value {
    let mut status = restore_success_status_inner(restore, resolved);
    // A restore that made it has no retry left to track (#813). A null on an
    // absent key is a no-op, so this costs nothing for a first-try success.
    status["retry"] = serde_json::Value::Null;
    status
}

fn restore_success_status_inner(
    restore: &Restore,
    resolved: Option<&kopiur_api::restore::ResolvedRestore>,
) -> serde_json::Value {
    match resolved.and_then(|r| r.resolution) {
        Some(kopiur_api::ResolutionOutcome::NoSnapshot) => {
            // Wave 2, finding 3c: name the derived path and the override.
            let msg = with_derived_source_path_hint(
                "no snapshot matched the source; provisioned an empty target volume \
                 (deploy-or-restore)"
                    .to_string(),
                &restore.spec.source,
                resolved
                    .and_then(|r| r.identity.as_ref())
                    .and_then(|i| i.source_path.as_deref()),
            );
            let conditions = io::upsert_condition(
                &existing_conditions(restore),
                "Resolved",
                true,
                NO_SNAPSHOT_CONTINUE_REASON,
                &msg,
                restore.metadata.generation,
            );
            restore_ready_status_on(
                restore,
                &conditions,
                RestorePhase::Completed,
                NO_SNAPSHOT_CONTINUE_REASON,
                &msg,
            )
        }
        Some(kopiur_api::ResolutionOutcome::Snapshot) => restore_ready_status(
            restore,
            RestorePhase::Completed,
            crate::consts::RESTORE_POPULATED_REASON,
            "the restore mover wrote the snapshot data into the target",
        ),
        // Outcome unknown (the mover's best-effort status PATCHes were both lost):
        // report completion truthfully without claiming data was written.
        None => restore_ready_status(
            restore,
            RestorePhase::Completed,
            "RestoreSucceeded",
            "the restore mover Job completed; see status.logTail for what was restored",
        ),
    }
}

/// Drive a restore-with-explicit-target: create the restore mover Job (writing
/// into the target PVC), then track it to terminal.
///
/// `selection` is `None` for deploy-or-restore (`onMissingSnapshot: Continue` with no
/// matching snapshot): the target PVC is still ensured (so `target.pvc` is provisioned
/// empty rather than left missing), but the mover is skipped and the restore completes
/// cleanly with a fresh, empty volume. A `Some` selection is either a concrete id or an
/// in-Job selector the mover resolves. `pinned` is the resolution in effect for
/// it (see [`RestoreDispatch::pinned`]).
#[allow(clippy::too_many_arguments)]
pub(super) async fn drive_direct_restore(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    selection: Option<&RestoreSelection>,
    pinned: Option<&ResolvedRestore>,
    source_target: Option<&kopiur_api::snapshot::PvcTargetRef>,
) -> Result<Action> {
    // Resolve where this restore's bytes go. DirectTarget is only reached for an
    // explicit PVC or stream target (populator routes to AwaitingClaim in the
    // reconcile dispatch). ONE exhaustive match over `RestoreTarget`, so a new
    // variant cannot compile until it decides what it writes into.
    //
    // `DirectDestination` exists purely to OWN the PVC name: `RestoreDestination`
    // borrows, and that borrow has to outlive the awaits between here and the
    // dispatch below. Resolving in two matches — one producing `Option<String>`,
    // one re-matching the target against it — is what the borrow used to force,
    // and it cost the type-safety property: a future non-PVC variant yielding
    // `None` compiled clean and produced a runtime `Invariant` error instead of a
    // compile error. Owning the intermediate collapses the second match to a
    // total, unreachable-free conversion.
    let direct: DirectDestination<'_> = match &restore.spec.target {
        RestoreTarget::PvcRef(r) => DirectDestination::Pvc(r.name.clone()),
        // `target.pvc` means the operator CREATES the PVC (ADR §3.6) — without
        // this the mover Job references a claim nobody made and sits Pending
        // forever (FailedScheduling: persistentvolumeclaim not found). This also
        // provisions the empty volume for the deploy-or-restore (no-snapshot) case.
        RestoreTarget::Pvc(t) => {
            // Under a Central repository a restore WITH data gets its PVC as a
            // claim on this Restore. The next pass sees the claim and hands the
            // restored volume over from the operator namespace.
            let as_claim =
                target_pvc_becomes_claim(ctx, restore, namespace, t, selection.is_some()).await?;
            ensure_restore_target_pvc(ctx, namespace, t, as_claim.then_some(name)).await?;
            if as_claim {
                return Ok(Action::requeue(std::time::Duration::from_secs(1)));
            }
            DirectDestination::Pvc(t.name.clone())
        }
        // A stream target creates nothing: the mover reads one virtual file out of
        // the snapshot and pipes it into a command's stdin.
        RestoreTarget::StreamExec(t) => DirectDestination::Stream(t),
        RestoreTarget::Populator(_) => {
            return Err(Error::Invariant(
                "DirectTarget restore reached with a populator target (should route to \
                 AwaitingClaim)"
                    .into(),
            ));
        }
    };
    let destination = direct.borrowed();

    let phase = restore.status.as_ref().and_then(|s| s.phase.as_ref());

    // Deploy-or-restore: no snapshot to write. The target PVC is ensured above (so a
    // `target.pvc` comes up empty rather than missing); a `pvcRef` already exists. Stamp
    // a terminal `Completed` via `restore_ready_status_on` (Ready=True) so the entry-guard
    // heal does NOT clobber this message with "the snapshot data was written" — there is no
    // mover here, so the controller is the sole writer (no two-writer race).
    let Some(selection) = selection else {
        if phase != Some(&RestorePhase::Completed) {
            let msg = "no snapshot found; provisioned an empty target volume (deploy-or-restore)";
            let conditions = io::upsert_condition(
                &existing_conditions(restore),
                "Resolved",
                true,
                NO_SNAPSHOT_CONTINUE_REASON,
                msg,
                restore.metadata.generation,
            );
            io::patch_status(
                api,
                name,
                restore_ready_status_on(
                    restore,
                    &conditions,
                    RestorePhase::Completed,
                    NO_SNAPSHOT_CONTINUE_REASON,
                    msg,
                ),
            )
            .await?;
        }
        return Ok(Action::requeue(std::time::Duration::from_secs(600)));
    };

    // #813: waiting out the backoff after a repository outage. Nothing is
    // written; the status already says when the next attempt starts.
    //
    // Read LIVE: a pass on a stale copy (one that still shows the failed Job's
    // `Restoring`) would find no Job, since the retry deleted it, and launch a
    // new one at once, skipping the backoff and the repository gate.
    let live_retry = io::live_conditions_source(api, name, restore)
        .await
        .and_then(|live| live.status)
        .and_then(|s| s.retry);
    if let Some(wait) = retry_wait(live_retry.as_ref(), chrono::Utc::now()) {
        return Ok(Action::requeue(std::time::Duration::from_secs(
            wait.as_secs().clamp(1, 600),
        )));
    }

    // The Job is named after the Restore — bounded to 57 characters, or its
    // pre-#887 name when an in-flight Job still carries it — and writes into
    // the explicit target PVC; the helper creates/tracks it, the phase writes
    // stay here. Resolved ONCE and threaded into every Job-name use below.
    let job_name = direct_restore_job_name(ctx, namespace, name).await?;
    let dispatch = RestoreDispatch {
        destination,
        source_target: source_target.cloned(),
        // A direct restore keeps the classic top-level status shape: it is the
        // only writer, so there is nothing to key by claim.
        claim_key: None,
        // One-shot: its Job name is never re-used.
        job_reuse: JobNameReuse::Fresh,
        // A direct target is a PVC (or a pod) of the Restore's own namespace.
        site: io::RestoreSite::InNamespace,
        pinned,
    };
    let outcome = match run_restore_mover(
        ctx, restore, api, namespace, &job_name, selection, &dispatch,
    )
    .await
    {
        Ok(outcome) => outcome,
        // #887: the apiserver refused the Job (or an object launched with
        // it). The same spec rebuilds the same object, so this is final:
        // `Failed` (Stalled=True) with the apiserver's reason, not a
        // silent transient retry.
        Err(err @ Error::ChildRejected { .. }) => {
            return mover_job_rejected(ctx, restore, api, name, phase, &err).await;
        }
        Err(e) => return Err(e),
    };
    match outcome {
        MoverOutcome::Succeeded { duration_secs } => {
            if let Some(secs) = duration_secs {
                ctx.metrics.set_restore_duration(restore, secs);
            }
            if phase != Some(&RestorePhase::Completed) {
                // A fresh read serves two purposes. (1) A deferred
                // (object-store/identity) resolution may have come up empty under
                // `Continue`: the mover pins the outcome to status.resolved before
                // its Job goes terminal, so the live object tells a real restore
                // from a deploy-or-restore-empty — without it the success message
                // would falsely claim "data was written". (2) The conditions BASE:
                // `restore_ready_status` rebuilds the conditions array from its
                // argument, and the watch-store copy driving this reconcile can
                // predate this controller's own launch-time condition patches
                // (SecurityContextInherited, the MoverPermitted clear) — on a
                // fast mover Job, building the terminal write on the stale copy
                // durably erased them (the condition-writers-clobber class,
                // caught by the recorded-identity restore e2e's 3s Job).
                let Some(live) = io::live_conditions_source(api, name, restore).await else {
                    return Ok(Action::requeue(std::time::Duration::from_secs(600)));
                };
                let resolved = live.status.as_ref().and_then(|s| s.resolved.clone());
                io::patch_status(api, name, restore_success_status(&live, resolved.as_ref()))
                    .await?;
            }
            Ok(Action::requeue(std::time::Duration::from_secs(600)))
        }
        MoverOutcome::Failed {
            job_uid,
            pod_attempts,
        } => {
            // #813: a repository outage is not final. `None` means it is.
            let failed = FailedMoverJob {
                job_uid,
                pod_attempts,
            };
            if let Some(action) =
                direct_mover_failed(ctx, restore, api, namespace, name, &job_name, Some(failed))
                    .await?
            {
                return Ok(action);
            }
            if phase != Some(&RestorePhase::Failed) {
                // Live conditions base for the same reason as the Succeeded arm.
                let Some(live) = io::live_conditions_source(api, name, restore).await else {
                    return Ok(Action::requeue(std::time::Duration::from_secs(120)));
                };
                io::patch_status(
                    api,
                    name,
                    restore_ready_status(
                        &live,
                        RestorePhase::Failed,
                        MOVER_JOB_FAILED_REASON,
                        "the restore mover Job failed. Fix: check the Job's pod logs, \
                         then create a new Restore",
                    ),
                )
                .await?;
            }
            Ok(Action::requeue(std::time::Duration::from_secs(120)))
        }
        MoverOutcome::Running { created } => {
            let (target_phase, reason, msg) = if created {
                (
                    RestorePhase::Restoring,
                    "MoverJobCreated",
                    "created the restore mover Job",
                )
            } else {
                (
                    RestorePhase::Restoring,
                    "MoverJobRunning",
                    "the restore mover Job is in flight",
                )
            };
            // A new Job always writes; a poll only on a phase flip.
            if created || phase != Some(&RestorePhase::Restoring) {
                // Live conditions base: on `created` this write follows the SAME
                // reconcile's inherit/compat condition patches (which re-read
                // live), so building on the reconcile-start copy would erase them
                // moments after they were written.
                let Some(live) = io::live_conditions_source(api, name, restore).await else {
                    return Ok(Action::requeue(std::time::Duration::from_secs(30)));
                };
                let mut status = restore_ready_status(&live, target_phase, reason, msg);
                arm_direct_retry(&mut status, &live);
                io::patch_status(api, name, status).await?;
            } else if restore.status.as_ref().is_some_and(|s| s.retry.is_none()) {
                // A Job launched by a build without retries (in flight across
                // the upgrade): arm it once, so an outage it hits is retried.
                // Decided on the LIVE object: a stale copy without a record
                // must not reset a live attempt count to zero.
                if let Some(live) = io::live_conditions_source(api, name, restore).await {
                    let mut arm = serde_json::json!({});
                    arm_direct_retry(&mut arm, &live);
                    if arm.get("retry").is_some() {
                        io::patch_status(api, name, arm).await?;
                    }
                }
            }
            Ok(Action::requeue(std::time::Duration::from_secs(30)))
        }
        MoverOutcome::Wedged { message } => {
            if phase != Some(&RestorePhase::Failed) {
                // Live conditions base, like the three arms above: this write
                // follows the SAME pass's launch-time condition patches (the
                // #464 inherit heal, `SecurityContextInherited`, the
                // `MoverPermitted` clear), and `restore_ready_status` rebuilds
                // the whole array from its argument.
                let Some(live) = io::live_conditions_source(api, name, restore).await else {
                    return Ok(Action::requeue(std::time::Duration::from_secs(120)));
                };
                io::patch_status(
                    api,
                    name,
                    restore_ready_status(
                        &live,
                        RestorePhase::Failed,
                        MOVER_POD_WEDGED_REASON,
                        &message,
                    ),
                )
                .await?;
            }
            Ok(Action::requeue(std::time::Duration::from_secs(120)))
        }
    }
}

/// Record a rejected restore mover Job (#887): `Failed` with reason
/// [`MOVER_JOB_REJECTED_REASON`] (so `Stalled=True`), the apiserver's answer in
/// the message, and a Warning Event. Written once: a Restore already `Failed`
/// only requeues. Terminal by design — [`direct_retry_eligibility`] never
/// re-runs a `MoverJobRejected` restore — and the slow requeue is just the
/// steady heartbeat.
pub(super) async fn mover_job_rejected(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    phase: Option<&RestorePhase>,
    err: &Error,
) -> Result<Action> {
    let requeue = Action::requeue(std::time::Duration::from_secs(600));
    // Exhaustive: a new phase must decide whether a rejection rewrites it.
    match phase {
        Some(RestorePhase::Failed) => return Ok(requeue),
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Unknown(_),
        )
        | None => {}
    }
    let message = mover_job_rejected_message(err);
    tracing::warn!(restore = %name, error = %err, "the API server rejected the restore mover Job");
    // Live conditions base, like every terminal write here: this pass may
    // already have patched launch-time conditions.
    let live = io::live_conditions_source(api, name, restore)
        .await
        .unwrap_or_else(|| restore.clone());
    io::patch_status(
        api,
        name,
        restore_ready_status(
            &live,
            RestorePhase::Failed,
            crate::consts::MOVER_JOB_REJECTED_REASON,
            &message,
        ),
    )
    .await?;
    io::publish_warning_event(
        ctx,
        restore,
        crate::consts::MOVER_JOB_REJECTED_REASON,
        crate::consts::RECREATE_RESTORE_ACTION,
        &message,
    )
    .await;
    Ok(requeue)
}

/// The `Ready=False`/`Stalled=True` message for a rejected restore mover Job:
/// what (the apiserver refused it), why (its own words, carried by `err`), and
/// the fix (a shorter Restore name, recreated). **Pure.**
pub(super) fn mover_job_rejected_message(err: &Error) -> String {
    format!(
        "the restore mover could not be created and this restore will not be retried: {err}. \
         For a Restore, recreate it with a shorter name (`kubectl kopiur restore --name`, at \
         most 57 characters), then delete this one"
    )
}

/// The steady pass for a Restore already in a terminal phase (the entry guard):
/// heal the kstatus once, reap the finished run's work-spec ConfigMap, and
/// settle into the slow heartbeat.
///
/// The kstatus conditions come from the controller's transition patch in
/// `drive_direct_restore` — which the MOVER's own terminal `phase` stamp races
/// past in the common case (its in-cluster PATCH carries `phase:
/// Completed`/`Failed` + logTail/failure but no conditions; the Job-completion
/// reconcile then already sees the terminal phase and lands HERE, never in the
/// Job branch). Heal once: patch ONLY phase + observedGeneration + conditions
/// (`restore_ready_status` carries nothing else, so the merge preserves the
/// mover-written logTail/failure/progress and the pinned resolution).
/// Self-gated by `kstatus_settled_for`, so a healed Restore never re-patches.
pub(super) async fn steady_terminal_restore(
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    phase: &RestorePhase,
) -> Result<Action> {
    if !kstatus_settled_for(restore, phase) {
        // Live conditions base: this reconcile is typically triggered by the
        // MOVER's own terminal-phase PATCH, and the watch-store copy carrying it
        // can predate this controller's launch-time condition patches
        // (SecurityContextInherited, the MoverPermitted clear). Rebuilding the
        // conditions array from that stale copy durably erased them on fast
        // mover Jobs (the condition-writers-clobber class, caught by the
        // recorded-identity restore e2e's 3s Job) — the heal must build on the
        // live object.
        let Some(live) = io::live_conditions_source(api, name, restore).await else {
            return Ok(Action::requeue(std::time::Duration::from_secs(600)));
        };
        let status = if phase == &RestorePhase::Completed {
            // The mover wrote `phase: Completed` + `status.resolved` in one
            // PATCH, so `resolved` is observed here — distinguish a real
            // restore from a deploy-or-restore that came up empty.
            let resolved = live.status.as_ref().and_then(|s| s.resolved.clone());
            restore_success_status(&live, resolved.as_ref())
        } else {
            restore_ready_status(
                &live,
                phase.clone(),
                MOVER_JOB_FAILED_REASON,
                "the restore mover failed. Fix: check status.failure and \
                 status.logTail, then create a new Restore",
            )
        };
        io::patch_status(api, name, status).await?;
    }
    Ok(Action::requeue(std::time::Duration::from_secs(600)))
}
