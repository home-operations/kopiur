//! Assembling and creating the backup mover Job: the cache volume, source
//! co-location, the Job itself, and the Job-creation status patch — the LAST
//! status write of the launch pass.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::Api;
use kube::runtime::controller::Action;

use kopiur_api::Origin;
use kopiur_api::repository::RepositoryRoute;

use kopiur_mover::workspec::MoverWorkSpec;

use crate::error::Result;
use crate::io;
use crate::jobs::{self, MoverJobInputs, VolumeMountSpec};

use super::{
    Admitted, LaunchMover, Pass, STALE_PIN_REQUEUE, Step, absent_claim_error, backup_cache_claim,
    backup_job_labels, cache_volume_spec, capture_job, clear_source_pvc_gate_if_parked,
    fold_slot_heal, handle_missing_source_pvc, job_limits, record_repository, resolved_run_status,
};

/// Everything the launch pipeline assembled for the mover Job.
pub(super) struct MoverJobParts {
    pub(super) work_spec: MoverWorkSpec,
    pub(super) source_volume: Option<VolumeMountSpec>,
    pub(super) repo_volume: Option<VolumeMountSpec>,
    pub(super) creds_secrets: Vec<jobs::CredsEnvFrom>,
    pub(super) owner: OwnerReference,
    pub(super) mover: LaunchMover,
    pub(super) mover_identity: io::MoverRunIdentity,
    pub(super) recorded: kopiur_api::RecordedSnapshotMeta,
    pub(super) staged_claim: Option<String>,
}

/// The mover pod's placement: `(affinity, tolerations)`.
type Placement = (
    Option<k8s_openapi::api::core::v1::Affinity>,
    Option<Vec<k8s_openapi::api::core::v1::Toleration>>,
);

/// Build and create the mover Job, then record the launch.
pub(super) async fn create_mover_job(
    pass: &Pass<'_>,
    origin: Origin,
    admitted: &Admitted,
    parts: MoverJobParts,
) -> Result<Action> {
    let (ctx, backup, _, namespace, name) = pass.parts();
    let MoverJobParts {
        mut work_spec,
        source_volume,
        repo_volume,
        creds_secrets,
        owner,
        mover,
        mover_identity,
        recorded,
        staged_claim,
    } = parts;
    let (config, repo, site) = (
        &admitted.recipe.config,
        &admitted.recipe.repo,
        &admitted.site,
    );
    let resolved_mover = &mover.resolved_mover;
    let mut labels = backup_job_labels(config, origin, &repo.repository_ref());
    mover_identity.decorate_labels(&mut labels);
    let mut limits = job_limits(backup);
    // moverDefaults.ttlSecondsAfterFinished applies unless the recipe's FailurePolicy
    // already set a TTL (ADR-0005 §12).
    if limits.ttl_seconds_after_finished.is_none() {
        limits.ttl_seconds_after_finished = resolved_mover.ttl_seconds_after_finished;
    }
    let (cache_volume, resolved_cache) =
        resolve_launch_cache(pass, admitted, &mover, &mut work_spec).await?;
    let (mover_affinity, mover_tolerations) =
        match colocate_mover(pass, admitted, resolved_mover, staged_claim.as_deref()).await? {
            Step::Go(placement) => placement,
            Step::Stop(action) => return Ok(action),
        };
    let job_name = site.job_name(name);
    let job_namespace = site.namespace(namespace);
    let inputs = MoverJobInputs {
        name: &job_name,
        namespace: job_namespace,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        limits,
        resources: resolved_mover.resources.clone(),
        // The fully-merged contexts (hardened ⊂ moverDefaults ⊂ recipe) — the same
        // values the privileged gate (`gate_privileged_mover`) ran on.
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: mover_tolerations,
        affinity: mover_affinity,
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: Vec::new(),
        annotations: Default::default(),
        cache_volume,
        scratch_volume: None,
        readiness_exec: None,
    };
    let mut job = jobs::build_job(&inputs)?;
    if let Some(action) = guard_central_job(pass, site, job_namespace, &mut job).await? {
        return Ok(action);
    }
    match repo.route()? {
        RepositoryRoute::Direct(_) => {}
        RepositoryRoute::Server(_) => record_repository(&pass.api, backup, repo).await?,
    }
    io::apply_mover_objects(&ctx.client, job_namespace, &job_name, None, &job).await?;
    // The Job exists: keep its pool slot reserved until a LIST shows it.
    // BEFORE `record_launch`, whose failure must not release a slot a running
    // Job occupies.
    if let Some(slot) = &admitted.slot {
        slot.created();
    }
    record_launch(pass, origin, admitted, &work_spec, resolved_cache, recorded).await
}

/// Resolve the cache VOLUME (emptyDir / sized-ephemeral / persistent PVC). A
/// persistent cache PVC is owned by the SnapshotPolicy so a warm cache survives
/// across individual Snapshot runs (ADR §3.1).
async fn resolve_launch_cache(
    pass: &Pass<'_>,
    admitted: &Admitted,
    mover: &LaunchMover,
    work_spec: &mut MoverWorkSpec,
) -> Result<(jobs::CacheVolume, kopiur_api::common::ResolvedCache)> {
    let (ctx, backup, _, namespace, _) = pass.parts();
    let (config, repo, site) = (
        &admitted.recipe.config,
        &admitted.recipe.repo,
        &admitted.site,
    );
    let recipe_mover = &mover.recipe_mover;
    let cache_spec = cache_volume_spec(repo, config, recipe_mover.as_ref());
    let resolved_volume =
        match backup_cache_claim(site, config, backup, namespace, &repo.repository_ref())? {
            Some(claim) => {
                crate::cache::resolve_cache_volume(
                    ctx,
                    &claim.namespace,
                    claim.owner,
                    &claim.name,
                    cache_spec.as_ref(),
                )
                .await?
            }
            None => crate::cache::per_run_cache_volume(cache_spec.as_ref()),
        };
    // #613: kopia's cache budgets must fit the volume ACTUALLY mounted. For a
    // persistent claim that is its live capacity (a pending or refused resize can
    // leave it smaller than the spec), so re-resolve against it here; for per-run
    // volumes this reproduces what `build_backup_run` already computed.
    let mut resolved_cache = crate::cache::cache_budgets_for_volume(
        crate::cache::effective_cache(repo, recipe_mover.as_ref().and_then(|m| m.cache.as_ref()))
            .as_ref(),
        &resolved_volume,
    )?;
    resolved_cache.claim =
        crate::cache::mounted_claim(&resolved_volume.volume, site.namespace(namespace));
    work_spec.cache = crate::cache::tuning_of(&resolved_cache);
    let cache_volume = resolved_volume.volume;
    Ok((cache_volume, resolved_cache))
}

/// RWO Multi-Attach avoidance: pin the mover to the node the source PVC is
/// attached to, so it co-locates with the app pod already holding the volume.
/// Only the single-`pvc` source needs this — an NFS source is network-mounted, so
/// a Multi-Attach error is impossible. The resolved `sourceColocation` mode
/// (default `Auto`) decides whether/how to pin. RWO multi-attach fix.
async fn colocate_mover(
    pass: &Pass<'_>,
    admitted: &Admitted,
    resolved_mover: &kopiur_api::common::ResolvedMover,
    staged_claim: Option<&str>,
) -> Result<Step<Placement>> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    let (config, site) = (&admitted.recipe.config, &admitted.site);
    // Co-locate on the EFFECTIVE source claim: the staged PVC when `copyMethod`
    // snapshotted/cloned (a fresh, unheld PVC → resolves to "no pin", so a staged backup
    // schedules freely and is fully decoupled from the source node), else the live PVC
    // (Direct → pin to the node already holding the RWO volume).
    let colo_claim = staged_claim.map(str::to_owned).or_else(|| {
        config
            .spec
            .sources
            .first()
            .and_then(|s| s.pvc.as_ref())
            .map(|p| p.name.clone())
    });
    let placement = match colo_claim {
        Some(claim) => {
            // Exhaustive over the outcome (no `_ =>`): the same 404 means
            // different things per claim kind, and only THIS caller knows which
            // kind `claim` is (#382 M5).
            match io::resolve_source_colocation(
                &ctx.client,
                site.namespace(namespace),
                &claim,
                resolved_mover.source_colocation,
            )
            .await?
            {
                io::ColocationOutcome::Resolved(decision) => {
                    // A previous launch attempt may have parked this Snapshot on
                    // the SourcePvcAvailable gate; flip it True now that the claim
                    // resolved — ONLY when the condition already exists, so the
                    // healthy wire stays byte-identical.
                    clear_source_pvc_gate_if_parked(api, backup, name, namespace, &claim).await?;
                    io::apply_colocation(
                        decision,
                        resolved_mover.affinity.clone(),
                        resolved_mover.tolerations.clone(),
                    )?
                }
                io::ColocationOutcome::SourcePvcAbsent {
                    namespace: pvc_ns,
                    name: pvc_name,
                } => {
                    // The staged claim (copyMethod Snapshot/Clone) is an
                    // operator-created PVC: its absence is a restage race, a
                    // transient retry — never the user-facing structural gate.
                    if staged_claim.is_some() {
                        return Err(absent_claim_error(true, &pvc_ns, &pvc_name));
                    }
                    // The DIRECT source PVC is gone: park behind the
                    // SourcePvcAvailable gate, fail terminally after the deadline.
                    return handle_missing_source_pvc(
                        ctx, api, backup, name, namespace, &pvc_ns, &pvc_name,
                    )
                    .await
                    .map(Step::Stop);
                }
            }
        }
        None => (
            resolved_mover.affinity.clone(),
            resolved_mover.tolerations.clone(),
        ),
    };
    Ok(Step::Go(placement))
}

/// Never apply over a Job that belongs to another Snapshot. And this run's own
/// Job can already exist when the pass that created it has not reached the
/// cache yet: leave it, and let the next pass find it. `Some` ends the pass.
async fn guard_central_job(
    pass: &Pass<'_>,
    site: &io::MoverSite,
    job_namespace: &str,
    job: &mut Job,
) -> Result<Option<Action>> {
    let (ctx, _, _, namespace, name) = pass.parts();
    let io::MoverSite::Central(_) = site else {
        return Ok(None);
    };
    let central_jobs: Api<Job> = Api::namespaced(ctx.client.clone(), job_namespace);
    if capture_job(&central_jobs, site, name, &pass.uid)
        .await?
        .is_some()
    {
        return Ok(Some(Action::requeue(STALE_PIN_REQUEUE)));
    }
    io::mark_central(&mut job.metadata, namespace, name, &pass.uid);
    Ok(None)
}

/// The Job-creation status patch: `Running`, the frozen resolved values, the
/// recorded identity, and the deferred slot heal.
async fn record_launch(
    pass: &Pass<'_>,
    origin: Origin,
    admitted: &Admitted,
    work_spec: &MoverWorkSpec,
    resolved_cache: kopiur_api::common::ResolvedCache,
    recorded: kopiur_api::RecordedSnapshotMeta,
) -> Result<Action> {
    let (_, backup, api, namespace, name) = pass.parts();
    let (config, repo, repo_ref) = (
        &admitted.recipe.config,
        &admitted.recipe.repo,
        &admitted.recipe.repo_ref,
    );
    let slot_heal = admitted.slot_heal;
    let mut status = serde_json::json!({
        "phase": "Running",
        "origin": origin.label_value(),
        // Freeze the run's resolved values (ADR §3.4). The deletion path
        // reads `resolved.repository` so cleanup still works once the
        // recipe is gone — the namespace-deletion cascade usually reaps the
        // SnapshotPolicy (no finalizer) before this Snapshot's finalizer runs.
        "resolved": resolved_run_status(config, namespace, work_spec, repo_ref, resolved_cache),
        // The SAME value written into the kopia `kopiur-meta` tag (`stamp_recorded_meta`) —
        // single source, so tag and status cannot diverge.
        "recorded": recorded,
    });
    // A previously PARKED run has just been admitted: flip
    // `RepositorySlotAvailable` to True here, in the pass's LAST status write,
    // so no later writer can resurrect the stale `False` (see `fold_slot_heal`).
    // `None` for every Snapshot that was never parked, which keeps this patch
    // byte-identical to a build without the pool gate.
    let pinned = repo.repository_ref();
    if let Some(conditions) = fold_slot_heal(api, backup, name, &pinned, slot_heal).await
        && let Some(obj) = status.as_object_mut()
        // Serializing a `Vec<Condition>` cannot fail — but a `null` fallback
        // here would DELETE the whole conditions array in the merge patch, so
        // on Err we skip the key entirely and leave the standing park for the
        // in-flight heal to clear on the next pass.
        && let Ok(value) = serde_json::to_value(&conditions)
    {
        obj.insert("conditions".to_string(), value);
    }
    io::patch_status(api, name, status).await?;
    tracing::info!(backup = %name, "created mover Job for backup");

    Ok(Action::requeue(Duration::from_secs(30)))
}
