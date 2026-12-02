//! Reaping and surveying a populator claim's artifacts (prime PVCs, mover Jobs).

use super::*;

/// Reap the populate artifacts of the claim recorded under `uid`: its prime PVC,
/// its mover `Job` + work-spec `ConfigMap`, and the `PersistentVolume` we
/// earmarked for it.
///
/// **Reason-gated, and that gate is a data-safety guard.**
/// [`fail_populate_hijacked`] leaves the prime PVC standing ON PURPOSE — it
/// holds the half-written restore, and a human may want it. Before the fan-out,
/// what protected it was the whole `Restore` short-circuiting at
/// [`phase_is_terminal_at_guard`] on `Failed`; the fan-out has to relax that
/// (one failed claim must not stop its siblings), so the protection lives HERE
/// instead — an exhaustive [`ClaimReason::artifacts_reapable`] match, never a
/// string compare that would silently stop matching if the literal moved.
///
/// **Idempotent, and silent when there is nothing to do.** It first LOOKS at
/// what actually exists and returns early — no deletes, no Event — when the
/// claim's artifacts are already gone. That matters twice: the ordinary "app
/// uninstalled" and "PVC re-applied over a `Populated` claim" flows would
/// otherwise publish a Warning saying a prime PVC and a mover Job were reaped
/// when both were finalized long ago; and the zero-claimant pass calls this for
/// every stale record it drops, which must not become a per-heartbeat write.
/// Every delete still tolerates an absent object, so it is safe on a
/// partially-completed handshake.
pub(super) async fn reap_claim_artifacts(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    claim_name: &str,
    uid: &str,
    reason: Option<&str>,
    pv: Option<&str>,
) -> Result<()> {
    if !claim_artifacts_reapable(reason) {
        // Either the hijacked case (the prime holds half-written data) or a
        // reason this build cannot read (fail closed, wave 2 finding 7). Both
        // leave `prime-<uid>` for a human.
        tracing::info!(
            %namespace, claim = %claim_name, reason = reason.unwrap_or("<none>"),
            prime = %prime_pvc_name(uid),
            "populator: keeping this claim's prime PVC (it may hold partial data); delete it by \
             hand when done"
        );
        return Ok(());
    }
    let prime = prime_pvc_name(uid);
    let job = populate_job_name(&restore.name_any(), uid);
    // Legacy artifacts: a claim adopted from a pre-#443 status was driven under
    // the SHARED `{restore}-populate` name, so its Job/ConfigMap live there.
    let legacy_job = legacy_populate_job_name(&restore.name_any());

    // The artifacts are where the restore pinned them, not necessarily here.
    let scope = ArtifactScope::of(restore, namespace);
    let survivors = surviving_populate_artifacts(ctx, &scope, &prime, &job, &legacy_job).await?;
    // Nothing of ours is left and no PV of ours needs settling: say nothing.
    if survivors.described.is_empty() && pv.is_none() {
        return Ok(());
    }

    // A lost rebind's PV holds real restored data: force `Retain` so tearing the
    // claim down never reclaims it. With no PV of ours there is nothing to settle.
    let action = match pv {
        Some(pv) => PrimePvAction::ForceRetain(pv),
        None => PrimePvAction::Leave,
    };
    finalize_populator(ctx, &scope, &job, &prime, action).await?;
    if survivors.legacy_job {
        io::delete_mover_run(&ctx.client, scope.namespace(), &legacy_job).await?;
    }
    let note = reaped_populate_artifacts_note(&survivors.described, claim_name, pv);
    tracing::info!(%namespace, restore = %restore.name_any(), claim = %claim_name, "{note}");
    io::publish_warning_event(
        ctx,
        restore,
        ORPHANED_PRIME_REAPED_REASON,
        RECREATE_CLAIM_TO_RESTORE_ACTION,
        &note,
    )
    .await;
    Ok(())
}

/// Which of one claim's populate artifacts are still standing (and not already
/// terminating).
///
/// Split out of [`reap_claim_artifacts`] so the reaper stays one decision — "is
/// there anything to do, and may I do it?" — and so the *reporting* of what was
/// reaped names only what actually existed. An object already being deleted is
/// NOT an artifact to reap: re-issuing the delete (and re-publishing the Event)
/// on every pass while it sits on a finalizer would be pure churn.
struct SurvivingArtifacts {
    /// Human-readable descriptions, for the Event/log note. Empty ⇒ nothing left.
    described: Vec<String>,
    /// Whether the shared pre-#443 `{restore}-populate` Job is among them.
    legacy_job: bool,
}

async fn surviving_populate_artifacts(
    ctx: &Context,
    scope: &ArtifactScope,
    prime: &str,
    job: &str,
    legacy_job: &str,
) -> Result<SurvivingArtifacts> {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;

    // Standing, and this restore's: an object of the same name that belongs to
    // another run is not an artifact of this claim.
    let live =
        |meta: &kube::core::ObjectMeta| meta.deletion_timestamp.is_none() && scope.owns(meta);
    let pvc_api: Api<PersistentVolumeClaim> =
        Api::namespaced(ctx.client.clone(), scope.namespace());
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), scope.namespace());
    let mut described = Vec::new();
    if pvc_api
        .get_opt(prime)
        .await?
        .is_some_and(|p| live(&p.metadata))
    {
        described.push(format!("prime PVC `{prime}`"));
    }
    if job_api
        .get_opt(job)
        .await?
        .is_some_and(|j| live(&j.metadata))
    {
        described.push(format!("populate Job `{job}`"));
    }
    // The shared pre-#443 name predates central execution, so a central restore
    // never ran under it. It is also only `<restore>-populate`: probing it in
    // the operator namespace would let a Restore's NAME pick another Job there.
    let legacy = legacy_job != job
        && !scope.is_central()
        && job_api
            .get_opt(legacy_job)
            .await?
            .is_some_and(|j| live(&j.metadata));
    if legacy {
        described.push(format!("legacy populate Job `{legacy_job}`"));
    }
    Ok(SurvivingArtifacts {
        described,
        legacy_job: legacy,
    })
}

/// The pre-#443 populate `Job` name — ONE name shared by every claim the
/// `Restore` ever populated. Only ever driven for a claim adopted from a legacy
/// status ([`adopt_legacy_claim`]); every fresh claim gets its own
/// [`populate_job_name`].
pub(super) fn legacy_populate_job_name(restore: &str) -> String {
    format!("{restore}-populate")
}
