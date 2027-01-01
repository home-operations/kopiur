//! The per-slot `kopia repository sync-to` mover Job: its deterministic name,
//! its credentials env, and its spawn.

use crate::consts::{
    COMPONENT_LABEL, REPLICATION_COMPONENT, REPLICATION_INSTANCE_LABEL, REPLICATION_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::metrics::ReplicationRunTrigger;
use crate::naming::suffixed_job_name;
use crate::replication_run::run_job_annotations;
use chrono::{DateTime, Utc};
use kopiur_api::{Backend, RepositoryReplication};
use std::collections::BTreeMap;

use super::build_replication_work_spec;

/// How long a finished replication Job lingers before TTL-reaping.
const REPLICATION_JOB_TTL_SECS: i64 = 3600;

/// Build + apply the per-slot replication mover Job.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_replication_job(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    job_name: &str,
    repl: &RepositoryReplication,
    repo: &ResolvedRepository,
    slot: DateTime<Utc>,
    trigger: ReplicationRunTrigger,
) -> Result<()> {
    let destination = Backend::from(repl.spec.destination.clone());
    // The DESTINATION is an inline backend on this CR (no Repository object
    // behind it), so its `tls.caBundleRef` resolves relative to the
    // RepositoryReplication's own namespace — the source's bundle was already
    // resolved by `resolve_repository_ref` and rides `repo.ca_bundle_pem`.
    let dest_ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        &destination,
        Some(namespace),
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    let work_spec =
        build_replication_work_spec(repl, repo, namespace, cr_name, dest_ca_bundle_pem)?;

    let mut labels = replication_job_labels(cr_name);
    // Pool membership, on the SOURCE repository: a `sync-to` mirror reads the
    // source repository, so it counts toward the SOURCE's
    // `spec.concurrency.maxConcurrentJobs`. (The destination is an inline
    // `Backend` on this CR — there is no repository object to have a pool.)
    // Keyed off the RESOLVED source identity, so a `sourceRef` written without
    // a namespace lands in the same pool as every other run against it.
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::RepositoryReplication,
        &repo.repository_ref(),
    ));
    // The slot the run covers, plus WHAT asked for it — the Job outlives the
    // reconcile that made it, and the trigger has to survive with it for the
    // outcome metric to attribute cron vs manual.
    let annotations = run_job_annotations(REPLICATION_SLOT_ANNOTATION, slot, trigger);

    // Source filesystem repos need the repo volume mounted; object stores reach the
    // backend over the network.
    let repo_volume = io::filesystem_repo_volume(
        &repo.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    // A filesystem DESTINATION needs its volume mounted too — `kopia repository
    // sync-to` writes the mirror into it. Carried in the `source_volume` slot (the Job
    // builder just turns it into a pod volume/mount at the destination's path, which
    // the webhook guarantees differs from the source repo's path, so the two mounts
    // never collide). Object-store destinations reach the backend over the network.
    let dest_volume = io::filesystem_repo_volume(
        &destination,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    let owner = io::owner_ref_for(repl, "RepositoryReplication")?;

    // Defensive re-checks of the admission rules (one validator, two callers):
    // (a) a same-kind static/workload-identity auth mix would leak the static side's
    // env into the workload-identity side's ambient credential chain; (b) the
    // destination's static credential Secret must co-reside with the Job (envFrom is
    // namespace-local and replication does not project credentials).
    // (c) no self-mirror: admission skips this when the source did not exist yet
    // at apply time (#677), so it is re-checked here against the live source.
    if !kopiur_api::validate::replication_destination_differs(&repo.backend, &destination) {
        return Err(Error::Validation(
            kopiur_api::ReplicationError::ReplicationDestinationSameAsSource {
                backend: repl.spec.destination.kind_str().to_string(),
            }
            .to_string(),
        ));
    }
    if let Err(e) = kopiur_api::validate::validate_replication_auth(
        &repo.backend,
        &destination,
        kopiur_api::validate::AuthPairKind::Replication,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    if let Some(path) =
        kopiur_api::validate::replication_filesystem_mount_collision(&repo.backend, &destination)
    {
        return Err(Error::Validation(
            kopiur_api::ReplicationError::ReplicationMountPathCollision { path }.to_string(),
        ));
    }
    if let Err(e) = kopiur_api::validate::validate_replication_destination_secret_namespace(
        &repl.spec.destination,
        namespace,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    // One replicate pod touches BOTH backends: a workload identity on either
    // names the SA the pod runs as (admission guarantees a both-WI pair agrees),
    // and an Azure-WI on either side requires the pod label.
    let mover_identity = io::ensure_mover_identity(
        &ctx.client,
        namespace,
        &[&repo.backend, &destination],
        ctx.mover_service_account.as_deref(),
        ctx.mover_role_kind.as_str(),
        &ctx.mover_clusterrole,
    )
    .await?;
    mover_identity.decorate_labels(&mut labels);

    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::replication(cr_name),
        &owner,
        repo,
        // RepositoryReplication has no credentialProjection of its own; the source
        // repo's Secret must co-reside (the CR lives in the source's namespace).
        false,
        repl.spec.source_ref.kind.kind_str(),
        &repl.spec.source_ref.name,
    )
    .await?;
    if creds.projected > 0 {
        ctx.metrics
            .inc_secrets_projected(namespace, creds.projected);
    }
    // The DESTINATION backend's own credentials (issue #200): one replicate pod
    // touches TWO backends. Verify the destination Secret is present before launching
    // a Job that would otherwise hang on a missing-Secret `envFrom` (a workload-
    // identity or filesystem destination carries no such Secret and is skipped).
    let dest_secret = repl.spec.destination.auth_secret_ref();
    if let Some(secret) = dest_secret {
        let dest_names = [secret.name.clone()];
        let creds_ctx = io::CredsContext {
            secret_names: &dest_names,
            repo_kind: "RepositoryReplication destination",
            repo_name: cr_name,
            repo_secret_namespace: secret.namespace.as_deref(),
        };
        io::ensure_creds_present(&ctx.client, namespace, &creds_ctx).await?;
    }
    // Source Secrets load verbatim (kopia reads the plain names at connect and
    // persists them); the destination Secret rides under `KOPIUR_DEST_`.
    let creds_secrets =
        replication_creds_env_from(creds.names, repo.direct()?.encryption(), dest_secret);

    let resolved_mover = kopiur_api::common::resolve_mover_spec(
        repo.mover_defaults.as_ref(),
        repl.spec.mover.as_ref(),
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover
            .ttl_seconds_after_finished
            .or(Some(REPLICATION_JOB_TTL_SECS)),
        ..JobLimits::default()
    };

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
        source_volume: dest_volume,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: Vec::new(),
        annotations,
        // #707 review: the resolved per-run cache volume (see `replication_cache`).
        cache_volume: crate::cache::replication_cache(
            resolved_mover.cache.as_ref(),
            std::num::NonZeroU32::MIN,
        )?
        .0,
        scratch_volume: None,
        readiness_exec: None,
    };
    let job = jobs::build_job(&inputs)?;
    io::apply_mover_objects(&ctx.client, namespace, job_name, None, &job).await?;
    Ok(())
}

/// Assemble the replication mover's `envFrom` credential set (issue #200): the
/// SOURCE repository's Secrets verbatim, plus the DESTINATION backend's Secret under
/// the [`DEST_ENV_PREFIX`](kopiur_api::creds::DEST_ENV_PREFIX) so its keys can't
/// collide with the source's identically named ones (the mover remaps them for the
/// `sync-to` subprocess only). The destination is appended WITHOUT deduping against
/// the source: a Secret referenced by both sides is loaded twice — once plain for the
/// source, once prefixed for the destination — because kopia reads the two copies
/// under different env-var names. A workload-identity or filesystem destination has
/// no auth Secret (`None`) and contributes nothing.
pub(super) fn replication_creds_env_from(
    source_names: Vec<String>,
    source_encryption: &kopiur_api::common::Encryption,
    dest_secret: Option<&kopiur_api::common::SecretRef>,
) -> Vec<jobs::CredsEnvFrom> {
    let mut creds = io::storage_creds(source_names, source_encryption);
    if let Some(secret) = dest_secret {
        creds.push(jobs::CredsEnvFrom::prefixed(
            secret.name.clone(),
            kopiur_api::creds::DEST_ENV_PREFIX,
        ));
    }
    creds
}

/// Deterministic, ≤52-char, DNS-1123-safe per-slot replication Job name:
/// `<cr>-repl-<unix_slot>` (truncate+hash long names, like maintenance).
pub(super) fn replication_job_name(cr: &str, slot: DateTime<Utc>) -> String {
    suffixed_job_name(cr, &format!("-repl-{}", slot.timestamp()))
}

/// The component + instance labels a `RepositoryReplication` mover Job carries
/// — exactly what `replication_run::job_selector` selects on. The instance
/// value is [`kopiur_api::naming::label_value`] of the CR name (#887). Pure.
pub(super) fn replication_job_labels(cr_name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            COMPONENT_LABEL.to_string(),
            REPLICATION_COMPONENT.to_string(),
        ),
        (
            REPLICATION_INSTANCE_LABEL.to_string(),
            kopiur_api::naming::label_value(cr_name),
        ),
    ])
}
