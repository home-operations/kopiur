//! #443: the fanned-out populator driver.
//!
//! A populator `Restore` is claimed by EVERY PVC whose `spec.dataSourceRef` names
//! it, not just the first one a LIST happened to return. Each claimant gets its
//! own prime PVC, mover `Job`, per-PVC kopia source path and record under
//! `status.claims.<pvc>`; the Restore's own phase is the AGGREGATE
//! (`plan::aggregate_claims`). One claim failing stalls the Restore but never
//! stops its siblings, and re-creating that claiming PVC re-arms it.

use super::*;

/// CSI volume-populator handshake for `target.populator: {}` (ADR-0005 §9),
/// fanned out over EVERY claiming PVC (#443).
///
/// Each claimant is driven independently — its own prime PVC, mover `Job`,
/// per-PVC kopia source path and `status.claims.<pvc>` record — and the pass
/// ends in ONE status patch carrying the aggregate phase, the kstatus trio and
/// every claim merge. A claim that fails stalls the `Restore` (so `kubectl wait`
/// and Flux see the failure) without stopping its siblings; re-creating that
/// claiming PVC mints a new uid, which re-arms the claim.
pub(super) async fn drive_populator_fanout(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    claimants: Claimants,
    repository_hold: Option<Box<RepositoryHold>>,
) -> Result<Action> {
    let prev: std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus> = restore
        .status
        .as_ref()
        .map(|s| s.claims.clone())
        .unwrap_or_default();

    // Zero claimants: the standing GitOps populator nothing has applied a
    // `dataSourceRef` for yet — or an app that has been torn down with its
    // populator left standing (the documented "living source" pattern).
    //
    // It is an END-OF-PASS writer like the N≥1 branch below, and that is
    // load-bearing: it must NULL the records of claimants that are gone in the
    // SAME patch that parks. Writing the park alone left them standing, so the
    // next pass 30 s later re-reaped them and re-published
    // `OrphanedPrimePvcReaped`, forever. With the nulls, the second pass is a
    // server-side no-op under the deep merge predicate.
    if claimants.consumers.is_empty() {
        return park_unclaimed_populator(ctx, restore, api, namespace, name, &prev).await;
    }

    // The upgrade path: a `Restore` written by a pre-fan-out operator carries
    // its single claim's state in the TOP-LEVEL status and nothing under
    // `claims`. Adopt it so an in-flight populate is driven under its old Job
    // name (never doubled) and a finished one is recorded as finished rather
    // than re-run. One legacy Job GET, only while `claims` is empty.
    //
    // Never for a central restore: central execution postdates that status
    // shape, and the adoption looks a Job up by the bare name `<restore>-populate`.
    let adopted = if ArtifactScope::of(restore, namespace).is_central() {
        std::collections::BTreeMap::new()
    } else {
        adopt_legacy_claims(ctx, restore, namespace, name, &claimants, &prev).await?
    };
    let prev = if adopted.is_empty() { prev } else { adopted };

    let live: Vec<(String, String)> = claimants
        .consumers
        .iter()
        .map(|c| (c.name_any(), c.uid().unwrap_or_default()))
        .collect();
    let plans = claim_plans(restore, &live, &prev, chrono::Utc::now());

    // Records whose claimant is gone: reap their artifacts and null the entry.
    let live_names: Vec<&str> = live.iter().map(|(n, _)| n.as_str()).collect();
    let gone = reap_gone_claims(ctx, restore, namespace, &prev, &live_names).await?;

    // Skip the cluster-wide `PersistentVolume` LIST — the expensive read on this
    // path — on the steady heartbeat. Mirrors the pre-#443
    // `settled_over_bound_claim` shortcut, per claim; the rule is pure and
    // unit-tested in [`pass_is_all_quiet`].
    let rebound = if pass_is_all_quiet(&gone, &plans, &live, &prev, &claimants.primes) {
        std::collections::BTreeMap::new()
    } else {
        our_rebound_pvs(ctx, namespace).await?
    };

    let mut cache = PassCache {
        repository_hold,
        ..PassCache::default()
    };
    let mut next: std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus> =
        std::collections::BTreeMap::new();
    let mut events: Vec<(String, ClaimEvent)> = Vec::new();
    let mut finalizers: Vec<(String, PostPatchFinalize)> = Vec::new();
    let mut requeue = 600u64;

    for ((claim, uid), drive) in live.into_iter().zip(plans) {
        let outcome = drive_one_claim(
            ctx,
            restore,
            api,
            namespace,
            name,
            &claimants,
            &prev,
            &rebound,
            &mut cache,
            (&claim, &uid),
            drive,
        )
        .await?;
        requeue = requeue.min(outcome.requeue);
        if let Some(event) = outcome.event
            && claim_transition(prev.get(&claim), &outcome.record)
        {
            events.push((claim.clone(), event));
        }
        if let Some(finalize) = outcome.after_patch {
            finalizers.push((claim.clone(), finalize));
        }
        next.insert(claim, outcome.record);
    }

    // ONE status patch per pass — see [`fanout_status`] for why it is built in a
    // single pure place rather than at each decision point.
    let current = restore
        .status
        .as_ref()
        .map(serde_json::to_value)
        .transpose()?;
    // LIVE conditions base. This is the pass's only top-level status write, but
    // `drive_one_claim` above already patched the same array from inside
    // `run_restore_mover` (the `CredentialsAvailable` clear, the #464 inherit heal) — and a
    // `conditions` patch REPLACES it. See `fanout_status`.
    let base = io::live_conditions(api, name, restore).await;
    let status = fanout_status(restore, &base, &prev, &next, &gone);
    io::patch_status_if_changed(api, name, current.as_ref(), status).await?;

    run_deferred_finalizers(
        ctx,
        &ArtifactScope::of(restore, namespace),
        name,
        finalizers,
    )
    .await?;

    for (claim, event) in events {
        tracing::warn!(%namespace, restore = %name, %claim, "{}", event.message);
        io::publish_warning_event(ctx, restore, event.reason, event.action, &event.message).await;
    }
    Ok(Action::requeue(std::time::Duration::from_secs(requeue)))
}

/// Tear down the artifacts of every handshake that completed on this pass —
/// ONLY after the end-of-pass status patch has landed.
///
/// The ordering is a data-safety property, not tidiness. `finalize_populator`
/// strips the rebind annotation — the only evidence the bound PV came from US —
/// so a crash between the strip and the status write would leave a restore that
/// genuinely ran looking like a claim we never touched: the next pass would read
/// it as `NothingToPopulate` and relabel it `TargetAlreadyBound` ("no restore
/// ran; delete the PVC"), over the volume holding the freshly restored data.
/// Deferring past the patch restores the pre-#443 ordering (status first,
/// teardown second) while keeping ONE conditions writer per pass; a crash before
/// this point simply replays the finalize.
async fn run_deferred_finalizers(
    ctx: &Context,
    scope: &ArtifactScope,
    name: &str,
    finalizers: Vec<(String, PostPatchFinalize)>,
) -> Result<()> {
    for (claim, finalize) in finalizers {
        let done = run_one_finalizer(ctx, scope, finalize).await?;
        tracing::info!(namespace = %scope.namespace(), restore = %name, %claim, "populator: {done}");
    }
    Ok(())
}

/// Carry out ONE deferred teardown and say what was done. Exhaustive over
/// [`PostPatchFinalize`].
async fn run_one_finalizer(
    ctx: &Context,
    scope: &ArtifactScope,
    finalize: PostPatchFinalize,
) -> Result<&'static str> {
    Ok(match finalize {
        PostPatchFinalize::HandoverComplete { job, prime, pv } => {
            let pv = PrimePvAction::RestoreOriginalPolicy(&pv);
            finalize_populator(ctx, scope, &job, &prime, pv).await?;
            "finalized the handshake"
        }
        // The prime may hold partial data a re-run would keep: delete it with
        // the Job, and the next attempt provisions a fresh one.
        PostPatchFinalize::ReapFailedRun {
            job,
            prime: Some(prime),
        } => {
            finalize_populator(ctx, scope, &job, &prime, PrimePvAction::Leave).await?;
            "removed the failed mover Job and its prime PVC before retrying"
        }
        PostPatchFinalize::ReapFailedRun { job, prime: None } => {
            reap_failed_populate_job(ctx, scope, &job).await?;
            "removed the failed mover Job before retrying"
        }
    })
}

/// Delete ONE failed populate Job (and its work-spec ConfigMap) and nothing
/// else: the prime PVC stays for the next attempt.
///
/// Site-aware exactly as [`finalize_populator`] is: the operator namespace
/// holds other tenants' objects, so a central Job is deleted only after
/// checking it is this restore's, and by exact identity; it has no work-spec
/// ConfigMap. Tolerates an absent Job, so a replay is harmless.
async fn reap_failed_populate_job(
    ctx: &Context,
    scope: &ArtifactScope,
    populate_job: &str,
) -> Result<()> {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::ConfigMap;
    let namespace = scope.namespace();
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    if scope.is_central() {
        if let Some(job) = job_api
            .get_opt(populate_job)
            .await?
            .filter(|job| scope.owns(&job.metadata))
        {
            let _ = io::delete_exact(&job_api, &job.metadata).await;
        }
        return Ok(());
    }
    let bg = kube::api::DeleteParams {
        propagation_policy: Some(kube::api::PropagationPolicy::Background),
        ..Default::default()
    };
    let _ = job_api.delete(populate_job, &bg).await;
    let cm_api: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), namespace);
    let _ = cm_api
        .delete(populate_job, &kube::api::DeleteParams::default())
        .await;
    Ok(())
}

/// The pass for a populator NOTHING claims: reap the artifacts of every record
/// whose claimant is gone, then write the `AwaitingClaim=True` park AND those
/// records' `null`s in ONE patch.
///
/// Splitting it out keeps [`drive_populator_fanout`] to the N≥1 story, but the
/// pairing is the point: writing the park alone left the stale records standing,
/// so the next pass 30 s later re-reaped them and re-published
/// `OrphanedPrimePvcReaped`, forever, for every app torn down with its populator
/// left in place. With the nulls in the same body the second pass is a
/// server-side no-op under the deep merge predicate.
async fn park_unclaimed_populator(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    prev: &std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus>,
) -> Result<Action> {
    let gone = reap_gone_claims(ctx, restore, namespace, prev, &[]).await?;
    let (reason, msg) = claims_summary(&ClaimsAggregate::NoClaims);
    let current = restore
        .status
        .as_ref()
        .map(serde_json::to_value)
        .transpose()?;
    io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        awaiting_claim_status(restore, reason, &msg, &gone),
    )
    .await?;
    Ok(Action::requeue(std::time::Duration::from_secs(30)))
}

/// Reap (and name for nulling) every claim record whose claimant is no longer
/// live. Returns the record keys to delete from `status.claims`.
///
/// The PV is passed as `None` — [`PrimePvAction::Leave`] — DELIBERATELY. A PV we
/// rebound was already forced `Retain` at rebind time and keeps that setting, so
/// the restored data survives the claimant's deletion; the only residue is a
/// stale `populator-original-reclaim-policy` annotation on an orphan PV, which
/// [`our_rebound_pvs`] indexes harmlessly (the uid can never match again). Do
/// NOT "fix" this into [`PrimePvAction::RestoreOriginalPolicy`]: that puts the
/// class default (usually `Delete`) back on a `Released` volume and reaps the
/// data with it.
async fn reap_gone_claims(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    prev: &std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus>,
    live_names: &[&str],
) -> Result<Vec<String>> {
    let mut gone = Vec::new();
    for (claim, record) in prev {
        if live_names.contains(&claim.as_str()) {
            continue;
        }
        if let Some(uid) = record.uid.as_deref() {
            reap_claim_artifacts(
                ctx,
                restore,
                namespace,
                claim,
                uid,
                record.reason.as_deref(),
                None,
            )
            .await?;
        }
        gone.push(claim.clone());
    }
    Ok(gone)
}

/// Seed `status.claims` from a LEGACY single-claim status, for the ONE claimant
/// the legacy handshake was actually about (#443's upgrade path).
///
/// The selection rule is pure and unit-tested ([`legacy_claimant`]): a surviving
/// uid-keyed `prime-<uid>` names the claim mid-handshake; failing that, exactly
/// one BOUND claimant is unambiguous however many claimants there are, because
/// the pre-fan-out driver could only ever populate one. That second arm is the
/// #443 reporter's own post-upgrade state — N claimants, one populated — where
/// adopting nothing relabels the populated PVC `TargetAlreadyBound`, "no restore
/// ran, delete the PVC", over the volume holding the restored data.
///
/// Gated by [`legacy_adoption`], so a brand-new `Restore`'s first claim does not
/// "adopt" the `Pending` park a zero-claim pass just wrote — while an in-flight
/// legacy populate, whose status the old operator never got to advance, is still
/// recognized by its live `prime-<uid>` and driven under its own Job name.
pub(super) async fn adopt_legacy_claims(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    name: &str,
    claimants: &Claimants,
    prev: &std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus>,
) -> Result<std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus>> {
    use k8s_openapi::api::batch::v1::Job;
    let mut adopted = std::collections::BTreeMap::new();
    let Some(status) = restore.status.as_ref() else {
        return Ok(adopted);
    };
    if !prev.is_empty() {
        return Ok(adopted);
    }
    // Exhaustive: a new adoption signal must decide what it means here.
    let evidence = match legacy_adoption(status, &claimants.consumers, &claimants.primes) {
        LegacyAdoption::PreFanoutStatus => "pre-fan-out status",
        LegacyAdoption::InFlightPrime => "a live prime for a live claimant",
        LegacyAdoption::No => return Ok(adopted),
    };
    let Some(consumer) = legacy_claimant(&claimants.consumers, &claimants.primes) else {
        return Ok(adopted);
    };
    // Drive an in-flight legacy populate under its OWN name, never a second
    // mover into the same prime.
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    let legacy_job = legacy_populate_job_name(name);
    let legacy = job_api
        .get_opt(&legacy_job)
        .await?
        .map(|_| legacy_job.as_str());
    if let Some(record) = adopt_legacy_claim(status, consumer, legacy) {
        tracing::info!(
            %namespace, restore = %name, claim = %consumer.name_any(), %evidence,
            "populator: adopted a pre-fan-out Restore status into status.claims"
        );
        adopted.insert(consumer.name_any(), record);
    }
    Ok(adopted)
}
