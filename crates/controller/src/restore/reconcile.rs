//! The `Restore` reconcile body: the entry guards and the exhaustive dispatch over
//! the target shape (direct target vs. populator fan-out).

use super::*;

/// Re-derive `kopiur_restore_duration_seconds` from `status.timing` so the series
/// survives a controller restart.
///
/// Mirrors how the policy reconciler re-seeds
/// `kopiur_snapshot_verified_timestamp_seconds` from `status.lastVerified`: the
/// CR is the durable record, the gauge is just a projection of it.
pub(super) fn reseed_restore_duration(restore: &Restore, ctx: &Context) {
    if restore.namespace().is_none() {
        return;
    }
    if let Some(secs) = recorded_restore_secs(restore) {
        ctx.metrics.set_restore_duration(restore, secs);
    }
}

/// How long a COMPLETED restore took, from `status.timing`. Pure. A failed run is
/// timed too, but restored nothing, so it has no duration to publish. `None` on
/// anything missing or malformed — an absent series is honest, a wrong one is
/// not.
pub(super) fn recorded_restore_secs(restore: &Restore) -> Option<i64> {
    let status = restore.status.as_ref()?;
    match status.phase.as_ref()? {
        RestorePhase::Completed => {}
        RestorePhase::Pending
        | RestorePhase::Resolving
        | RestorePhase::Restoring
        | RestorePhase::Failed
        | RestorePhase::Unknown(_) => return None,
    }
    let timing = status.timing.as_ref()?;
    let start = crate::snapshot_policy::rfc3339_unix_secs(timing.start_time.as_deref()?)?;
    let end = crate::snapshot_policy::rfc3339_unix_secs(timing.end_time.as_deref()?)?;
    // A negative duration means the clock moved; publishing it would be worse
    // than publishing nothing.
    end.checked_sub(start).filter(|s| *s >= 0)
}

pub(super) async fn reconcile_inner(restore: &Restore, ctx: &Context) -> Result<Action> {
    let namespace = restore
        .namespace()
        .ok_or_else(|| Error::Invariant("Restore has no namespace".into()))?;
    let name = restore.name_any();
    let api: Api<Restore> = Api::namespaced(ctx.client.clone(), &namespace);

    // A `Restore` is only ever seen deleting when it carries the central
    // cleanup finalizer; nothing else holds one. Checked before validation: a
    // spec that no longer validates must still be cleaned up after.
    if restore.metadata.deletion_timestamp.is_some() {
        return finalize_central_restore(restore, ctx, &api, &name).await;
    }

    if let Err(e) = validate::validate_restore(&restore.spec) {
        return Err(Error::Validation(e.to_string()));
    }

    // A populator restore rebinds cluster-scoped PersistentVolumes and reads
    // StorageClasses — permanent 403s under a namespaced install's Role RBAC.
    // Refuse up front with the fix (Structural: surfaced as an event + long
    // requeue) instead of letting the handshake wedge on retried 403s while
    // the consumer PVC sits Pending with no explanation.
    if matches!(restore.spec.target, RestoreTarget::Populator(_))
        && matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_))
    {
        return Err(Error::Validation(populator_needs_cluster_scope_message()));
    }

    let delivery = target_pvc_delivery(ctx, restore, &namespace, &name).await?;
    let state = populator_state(&restore.spec.target, delivery);

    // Already terminal: a Restore is one-shot. Once Completed/Failed there is
    // nothing left to do until the spec changes, so don't re-resolve, re-pin a
    // fresh timestamp, or re-write the phase — each of which would churn status and
    // self-trigger another reconcile (the same hot-loop class as the repo bug).
    // Mirrors the Snapshot reconciler's terminal discipline. (A `Completed` populator
    // is NOT terminal here — see `phase_is_terminal_at_guard`.)
    match restore.status.as_ref().and_then(|s| s.phase.as_ref()) {
        Some(phase) if phase_is_terminal_at_guard(phase, state) => {
            // #813: a direct restore whose mover could not reach the repository
            // is not finished. Exhaustive, so a new eligibility must decide.
            match direct_retry_eligibility(restore, chrono::Utc::now()) {
                RetryEligibility::Eligible => {
                    let job_name = direct_restore_job_name(ctx, &namespace, &name).await?;
                    if let Some(action) =
                        direct_mover_failed(ctx, restore, &api, &namespace, &name, &job_name, None)
                            .await?
                    {
                        return Ok(action);
                    }
                }
                RetryEligibility::NotEligible => {}
            }
            return steady_terminal_restore(ctx, restore, &api, &name, phase).await;
        }
        // A phase this build cannot read is NOT terminal, so the reconcile
        // proceeds and will re-derive (and overwrite) the phase from the mover
        // Job below. That self-heal is the right default — the resolution is
        // PINNED in `status.resolved` and never re-resolved, so re-driving
        // restores the same snapshot into the same target rather than
        // retargeting — but it must never be silent.
        Some(phase @ RestorePhase::Unknown(_)) => {
            io::warn_unreadable_phase("Restore", &namespace, &name, phase.label());
        }
        Some(
            RestorePhase::Pending
            | RestorePhase::Resolving
            | RestorePhase::Restoring
            | RestorePhase::Completed
            | RestorePhase::Failed,
        )
        | None => {}
    }

    // #813: a direct restore waiting to run again after a repository outage
    // whose retry budget ran out (`repositoryRetry.within`, `maxAttempts`, or
    // retries turned off) stops HERE, before the repository gate and before any
    // launch, so it is recorded as soon as the deadline passes and never writes
    // into its target afterwards.
    if state == PopulatorState::DirectTarget
        && let Some(action) = stop_spent_direct_retry(restore, &api, &name).await?
    {
        return Ok(action);
    }

    // §3: pin the resolved source kind to status so the SOURCE printer column shows
    // where the restore reads from. Deterministic (from the spec source variant), so
    // an unchanged value is a no-op patch.
    let source_kind = source_mode(&restore.spec.source);
    if restore
        .status
        .as_ref()
        .and_then(|s| s.source_kind.as_deref())
        != Some(source_kind)
    {
        io::patch_status(
            &api,
            &name,
            serde_json::json!({ "sourceKind": source_kind }),
        )
        .await?;
    }

    // Repository-readiness gate (the Restore peer of the Snapshot reconciler's,
    // #345): don't act on a restore whose repository is not `Ready` (backend
    // unreachable — the breaker is open). It runs HERE — after the terminal guard
    // (so terminal restores are untouched) and BEFORE the resolution/`waitTimeout`
    // machinery and any mover dispatch — because everything past this point either
    // applies `onMissingSnapshot` once the wait window closes (for `fromPolicy`
    // that defaults to `Continue`, which would provision an EMPTY volume off the
    // back of an outage) or fans out a mover Job that can only fail
    // `kopia repository connect` — and a Failed Restore is terminal (one-shot),
    // so a transient outage would permanently fail it. A not-Ready repository
    // therefore DEFERS (requeue); it never fakes a missing-snapshot outcome and
    // never launches a doomed Job.
    //
    // Matched exhaustively (CLAUDE.md), and both parking arms return BEFORE
    // `ensure_wait_anchor` below — which is the whole of #393: a restore whose
    // repository could not even be looked up must not open (and start spending)
    // its `waitTimeout` window.
    //
    // The gate hands back THE `Restore` the rest of this pass must use, and
    // `restore` is rebound to it: unchanged in the ordinary case, and a carried
    // copy holding the cleared conditions when the gate cleared a stale
    // `ReferentAvailable=False`. Every condition writer below rebuilds the array
    // from this `restore`, and four of them (the gate parks in
    // `run_restore_mover`) patch UNCONDITIONALLY — continuing from the
    // reconcile-start copy would re-write the `False` just cleared and alternate
    // the two writes on every requeue, forever. See `restore_with_conditions`.
    let gated;
    let repository_hold;
    let restore = match gate_on_repository_readiness(
        ctx,
        restore,
        &api,
        &namespace,
        &name,
        state == PopulatorState::AwaitingClaim,
    )
    .await?
    {
        RepositoryGate::Proceed(carried, hold) => {
            gated = carried;
            repository_hold = hold;
            gated.get()
        }
        RepositoryGate::Held(action) | RepositoryGate::Undetermined(action) => {
            return Ok(action);
        }
    };

    // Populator vs direct target: two entirely different pipelines, and #443 is
    // why the split is HERE rather than after a shared resolution block. A
    // populator resolves PER CLAIM — each claiming PVC gets its own kopia source
    // path, its own pin and its own `waitTimeout` window — so a single top-level
    // `status.resolved` written before the dispatch would pin whichever claim
    // resolved first and hand it to every sibling. Exhaustive over
    // [`PopulatorState`].
    match state {
        PopulatorState::AwaitingClaim => {
            // `target.pvc` by handover: the operator is the author of the claim,
            // and the claim inherits what the direct pass already decided.
            let seeded;
            let restore = match &restore.spec.target {
                RestoreTarget::Pvc(template) => {
                    ensure_restore_target_pvc(ctx, &namespace, template, Some(&name)).await?;
                    match carry_handover_pin(ctx, restore, &api, &namespace, &name, template)
                        .await?
                    {
                        Some(carried) => {
                            seeded = carried;
                            &*seeded
                        }
                        None => restore,
                    }
                }
                RestoreTarget::PvcRef(_)
                | RestoreTarget::Populator(_)
                | RestoreTarget::StreamExec(_) => restore,
            };
            // ONE namespaced PVC LIST for the pass: every claimant, plus the
            // prime PVCs this Restore owns (which is what lets a settled claim's
            // "is my prime really gone?" check cost no extra GET).
            let mut claimants =
                claiming_pvcs(ctx, &namespace, &name, restore.uid().as_deref()).await?;
            // Where this restore's prime PVCs and mover Jobs live. Committed
            // (finalizer, then pin) before the first of them is created, and
            // every function below reads it back off THE `restore` it is given,
            // so the pass continues with the object that carries the pin.
            let committed;
            let restore = match commit_populate_site(ctx, restore, &api, &name, &claimants).await? {
                SiteCommit::Unchanged => restore,
                SiteCommit::Carried(carried) => {
                    committed = carried;
                    &*committed
                }
                SiteCommit::Stop(action) => return Ok(action),
            };
            // A central restore's primes are in the operator namespace, which
            // the claim LIST above did not cover.
            if let io::RestoreSite::Central { namespace: central } =
                io::RestoreSite::pinned(restore.status.as_ref())
            {
                claimants.primes =
                    central_primes(ctx, &central, &restore.uid().unwrap_or_default()).await?;
            }
            // The `waitTimeout` window is PER CLAIM ONLY (wave 2, finding 4):
            // each claim's record opens its own window on its first pass
            // (`claim_wait_window`) and the Restore-level `waitStartedAt` is the
            // DirectTarget's — stamping it here made later siblings measure
            // their window from the first claimant's anchor.
            drive_populator_fanout(
                ctx,
                restore,
                &api,
                &namespace,
                &name,
                claimants,
                repository_hold,
            )
            .await
        }
        PopulatorState::DirectTarget => {
            drive_direct_target(ctx, restore, &api, &namespace, &name).await
        }
    }
}
