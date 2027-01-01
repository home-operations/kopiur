//! Maintenance mover-Job assembly: per-slot deterministic names, labels, the work
//! spec, limits, and the single-flight lookup.

use crate::config;
use crate::consts::{
    API_VERSION, COMPONENT_LABEL, MAINTENANCE_COMPONENT, MAINTENANCE_INSTANCE_LABEL,
    MAINTENANCE_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::Result;
use crate::io;
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::naming::suffixed_job_name;
use crate::snapshot::{backend_to_repository_connect, job_terminal_state};
use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::Maintenance;
use kopiur_kopia::MaintenanceMode;
use kopiur_mover::workspec::{
    MaintenanceOp, MoverOptions, MoverWorkSpec, Operation, ResolvedIdentity, TargetRef,
};
use kube::Api;
use kube::api::ListParams;
use std::collections::BTreeMap;

/// How long a finished maintenance Job lingers before the TTL controller reaps
/// it (G2). Long enough that the controller reliably observes the terminal state
/// on its requeue cadence; short enough that per-slot Jobs do not pile up.
const MAINTENANCE_JOB_TTL_SECS: i64 = 3600;

/// The mover `MaintenanceOp` for one run of `maint`: the lease parameters the
/// mover's lease decision needs, verbatim from `spec.ownership` — including
/// `ownerAliases` (M6), without which a Maintenance migrated to a
/// cluster-qualified lease would see kopia's still-recorded legacy owner as
/// foreign and yield forever instead of claiming + re-stamping it. Pure so the
/// threading is unit-testable.
pub(super) fn maintenance_op(maint: &Maintenance, mode: MaintenanceMode) -> MaintenanceOp {
    MaintenanceOp {
        mode,
        owner: maint.spec.ownership.owner.clone(),
        owner_aliases: maint.spec.ownership.owner_aliases.clone(),
        takeover_policy: maint.spec.ownership.takeover_policy,
    }
}

/// The label set a maintenance mover `Job` (and its pod) carries.
///
/// Extracted from [`spawn_maintenance_job`] so the exact set is assertable
/// without a cluster — most importantly that it does NOT carry
/// [`kopiur_api::consts::REPO_POOL_LABEL`]. Maintenance is the *cure* for an
/// overloaded repository, so parking it behind a saturated backup pool would
/// make a struggling repository permanently unmaintainable
/// ([`crate::pool::counts_toward_repo_pool`]).
pub(crate) fn maintenance_job_labels(cr_name: &str) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        COMPONENT_LABEL.to_string(),
        MAINTENANCE_COMPONENT.to_string(),
    );
    // Bounded (#887): identical to the name up to 63 characters.
    labels.insert(
        MAINTENANCE_INSTANCE_LABEL.to_string(),
        kopiur_api::naming::label_value(cr_name),
    );
    labels
}

/// Build + apply the per-slot work-spec ConfigMap and mover Job.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_maintenance_job(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    job_name: &str,
    maint: &Maintenance,
    repo: &io::ResolvedRepository,
    mode: MaintenanceMode,
    slot: DateTime<Utc>,
) -> Result<()> {
    // Effective cache config (repository cacheDefaults overlaid by this Maintenance's
    // mover.cache, ADR §3.1) drives both the connect budgets and the cache volume.
    let effective_cache = crate::cache::effective_cache(
        repo,
        maint.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
    );
    // The budgets need the cache volume's capacity, which is only known once the
    // volume is resolved below (a persistent claim's LIVE size, #613); they are
    // filled in there.
    let cache = kopiur_kopia::CacheTuning::default();
    let mut work_spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Maintenance(maintenance_op(maint, mode)),
        // Maintenance does not snapshot, so the identity is a stable sentinel
        // (like bootstrap's) — it is not a kopia snapshot source.
        identity: ResolvedIdentity {
            username: "kopiur-maintenance".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(
            &repo.backend,
            repo.mode,
            repo.ca_bundle_pem.clone(),
        )?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "Maintenance".to_string(),
            name: cr_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache,
        // Apply the repo throttle to the maintenance connection too (§13(e)).
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    };

    let mut labels = maintenance_job_labels(cr_name);

    let mut annotations = BTreeMap::new();
    annotations.insert(MAINTENANCE_SLOT_ANNOTATION.to_string(), slot.to_rfc3339());

    // Filesystem repos need the repo volume (PVC or inline NFS) mounted read-write;
    // object stores reach the backend over the network (creds via env), so none.
    let repo_volume = io::filesystem_repo_volume(
        &repo.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    let owner = io::owner_ref_for(maint, "Maintenance")?;

    // The maintenance mover Job runs in this namespace as the dedicated mover SA
    // or the user's workload-identity SA (not the operator SA, which does not
    // exist here). Resolve the run identity FIRST — before resolving credentials,
    // which can fail (e.g. a ClusterRepository's Secret is absent here and
    // projection is off). The identity is a prerequisite independent of creds;
    // establishing it first means a missing-creds retry still leaves the RBAC in
    // place, and every other mover path (Snapshot/Restore/bootstrap) establishes
    // this too. Without it the Job FailedCreates with `serviceaccount ... not
    // found` and never schedules a pod (ADR §4.12).
    let mover_identity = io::ensure_mover_identity(
        &ctx.client,
        namespace,
        &[&repo.backend],
        ctx.mover_service_account.as_deref(),
        ctx.mover_role_kind.as_str(),
        &ctx.mover_clusterrole,
    )
    .await?;

    // Resolve the credential Secret(s) the mover loads via envFrom. A maintenance
    // Job for a ClusterRepository lands in a namespace that often lacks the source
    // Secret, so projection (`spec.credentialProjection`) is especially useful here:
    // the operator copies it in, owned by this Maintenance. Errors propagate as
    // MissingDependency (Transient) and the run requeues.
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::maintenance(cr_name),
        &owner,
        repo,
        maint
            .spec
            .credential_projection
            .as_ref()
            .is_some_and(|p| p.enabled),
        maint.spec.repository.kind.kind_str(),
        &maint.spec.repository.name,
    )
    .await?;
    if creds.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(namespace, creds.projected);
    }
    let creds_secrets = io::repo_creds(creds.names, &repo.route()?.credentials());

    // Resolve the cache VOLUME; a persistent cache PVC is owned by this Maintenance.
    let resolved_volume = crate::cache::resolve_cache_volume(
        ctx,
        namespace,
        io::CachePvcOwner::Reference(owner.clone()),
        &format!("kopiur-cache-{cr_name}"),
        effective_cache.as_ref(),
    )
    .await?;
    work_spec.cache = crate::cache::tuning_of(&crate::cache::cache_budgets_for_volume(
        effective_cache.as_ref(),
        &resolved_volume,
    )?);
    let cache_volume = resolved_volume.volume;

    // Resolve the maintenance mover's effective security context (explicit or inherited)
    // and merge the repository's moverDefaults under it (`hardened ⊂ moverDefaults ⊂
    // recipe`, ADR-0004 §1/§2). Previously the maintenance mover passed its raw
    // securityContext and ran NO privileged gate — both fixed here so a maintenance
    // mover is hardened/gated exactly like backup/restore (and inherits moverDefaults,
    // closing the drift the ClusterRepository hardcoded-context bug caused).
    // No backup source PVC for maintenance — `pvcConsumer` is not valid here.
    //
    // A bare `?` on purpose (#464): an unresolvable live-pod `workloadSelector` now returns
    // `Error::InheritSourceMissing`, so maintenance deliberately inherits its Structural
    // cadence (300s, up from the old Transient 30s) and its selector-naming message, but NOT
    // the `SecurityContextResolved` gate condition — that gate's scope is
    // `GateScope::SnapshotOrRestore`, and broadening the registry to a third kind was judged
    // not worth it for a mover that reads no user data. The Warning Event still names the
    // selector, so the hold is not silent.
    let (effective_sc, effective_pod_sc) = io::resolve_mover_security_contexts(
        &ctx.client,
        namespace,
        maint.spec.mover.as_ref(),
        None,
        // `inheritSecurityContextFrom.snapshot` is restore-only (admission-rejected
        // on Maintenance), so there is never a recorded source here either.
        None,
    )
    .await?
    .contexts;
    let resolved_mover = kopiur_api::common::resolve_mover_spec_with_contexts(
        repo.mover_defaults.as_ref(),
        maint.spec.mover.as_ref(),
        effective_sc.as_ref(),
        effective_pod_sc.as_ref(),
    );
    let privileged_mode = maint.spec.mover.as_ref().and_then(|m| m.privileged_mode);
    // A no-op today (maintenance touches only the repository; see
    // `MoverOperation::privileged_capabilities`), routed through the same rule as backup
    // and restore so the per-operation grant has one definition.
    let resolved_mover = resolved_mover.with_privileged_mode(
        privileged_mode,
        kopiur_api::common::MoverOperation::Maintenance,
    );
    if kopiur_api::common::requires_privilege_resolved(
        Some(&resolved_mover.security_context),
        resolved_mover.pod_security_context.as_ref(),
        privileged_mode,
    ) && !io::namespace_allows_privileged_movers(&ctx.client, namespace).await?
    {
        let sa = ctx
            .mover_service_account
            .as_deref()
            .unwrap_or(config::DEFAULT_MOVER_NAME);
        // Same attribution as the Snapshot/Restore gates: a `moverDefaults`
        // elevation must not read as "edit this Maintenance".
        let repo_ref = repo.repository_ref();
        let layer = io::attribute_elevation(
            false,
            maint
                .spec
                .mover
                .as_ref()
                .is_some_and(|m| m.requires_privilege()),
            io::mover_defaults_require_privilege(repo.mover_defaults.as_ref()),
        );
        let (carrier_kind, carrier_name, carrier_field) = match layer {
            io::ElevationLayer::Invocation | io::ElevationLayer::Recipe => {
                ("Maintenance", cr_name, "spec.mover")
            }
            io::ElevationLayer::RepositoryDefaults => (
                repo_ref.kind.kind_str(),
                repo_ref.name.as_str(),
                "spec.moverDefaults",
            ),
            io::ElevationLayer::Composed => (
                "Maintenance",
                cr_name,
                "spec.mover (including any securityContext it inherits from a workload)",
            ),
        };
        let msg =
            io::privileged_mover_message(carrier_kind, carrier_name, carrier_field, namespace, sa);
        tracing::warn!(maintenance = %cr_name, namespace = %namespace, "{msg}; skipping maintenance run");
        return Ok(());
    }

    let mut limits = maintenance_job_limits(maint);
    if let Some(ttl) = resolved_mover.ttl_seconds_after_finished {
        limits.ttl_seconds_after_finished = Some(ttl);
    }
    mover_identity.decorate_labels(&mut labels);
    let inputs = MoverJobInputs {
        name: job_name,
        namespace,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        limits,
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume: None,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: Vec::new(),
        annotations,
        cache_volume,
        scratch_volume: None,
        readiness_exec: None,
    };

    let job = jobs::build_job(&inputs)?;
    io::apply_mover_objects(&ctx.client, namespace, job_name, None, &job).await?;
    Ok(())
}

/// Job limits for a maintenance run: backoff/deadline from `failurePolicy`
/// (falling back to defaults), plus a TTL so finished per-slot Jobs self-reap.
fn maintenance_job_limits(maint: &Maintenance) -> JobLimits {
    let base = JobLimits::default();
    match &maint.spec.failure_policy {
        Some(fp) => JobLimits {
            backoff_limit: fp.backoff_limit.unwrap_or(base.backoff_limit),
            active_deadline_seconds: fp.active_deadline_seconds,
            ttl_seconds_after_finished: Some(MAINTENANCE_JOB_TTL_SECS),
        },
        None => JobLimits {
            ttl_seconds_after_finished: Some(MAINTENANCE_JOB_TTL_SECS),
            ..base
        },
    }
}

/// Deterministic, ≤52-char, DNS-1123-safe Job name for a maintenance slot (G1).
/// `<cr>-<q|f>-<unix_slot>`, truncating the CR component and appending a stable
/// hash when the full name would overflow (the Job name is copied into the
/// 63-char `job-name` label and the Job controller suffixes pod names).
pub(super) fn maintenance_job_name(cr: &str, mode: MaintenanceMode, slot: DateTime<Utc>) -> String {
    let m = match mode {
        MaintenanceMode::Quick => "q",
        MaintenanceMode::Full => "f",
    };
    suffixed_job_name(cr, &format!("-{m}-{}", slot.timestamp()))
}

/// The label selector matching every mover Job of the `Maintenance` CR
/// `cr_name` (cron and manual alike) — see [`maintenance_job_labels`], whose
/// bounded `label_value` it selects on.
pub(crate) fn maintenance_job_selector(cr_name: &str) -> String {
    format!(
        "{COMPONENT_LABEL}={MAINTENANCE_COMPONENT},{}",
        kopiur_api::naming::name_label_selector(MAINTENANCE_INSTANCE_LABEL, cr_name)
    )
}

/// Whether any non-terminal maintenance Job carries this `Maintenance` CR's
/// name label (the single-flight gate, G3).
///
/// Deliberately keyed on the NAME, not the owner uid (unlike the outcome
/// fold, [`super::owned_by_maintenance`]): a still-running Job of a deleted
/// namesake is still a kopia maintenance run against the repository, holding
/// its lease and its I/O. Spawning beside it would run two maintenance movers
/// at once — exactly what G3 forbids — so it keeps blocking until it ends or
/// is garbage-collected. It never contributes an outcome.
pub(super) async fn has_active_maintenance_job(job_api: &Api<Job>, cr_name: &str) -> Result<bool> {
    let selector = maintenance_job_selector(cr_name);
    let jobs = job_api
        .list(&ListParams::default().labels(&selector))
        .await?;
    Ok(jobs.items.iter().any(|j| job_terminal_state(j).is_none()))
}
