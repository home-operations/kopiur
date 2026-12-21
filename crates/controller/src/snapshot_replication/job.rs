//! The per-slot `kopia snapshot migrate` mover Job: its deterministic name and
//! its spawn.

use crate::consts::{
    COMPONENT_LABEL, SNAPSHOT_REPLICATION_COMPONENT, SNAPSHOT_REPLICATION_INSTANCE_LABEL,
    SNAPSHOT_REPLICATION_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, JobLimits, MoverJobInputs};
use crate::metrics::ReplicationRunTrigger;
use crate::naming::suffixed_job_name;
use crate::replication_run::run_job_annotations;
use chrono::{DateTime, Utc};
use kopiur_api::SnapshotReplication;
use kopiur_api::common::RepositoryRef;
use std::collections::BTreeMap;

use super::{
    SNAPSHOT_REPLICATION_KOPIA_CACHES, build_snapshot_replication_work_spec, resolve_srepl_creds,
};

/// How long a finished snapshot-replication Job lingers before TTL-reaping.
const SNAPSHOT_REPLICATION_JOB_TTL_SECS: i64 = 3600;

// --- Job spawn ---------------------------------------------------------------

/// Build + apply the per-slot snapshot-replication mover Job.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_snapshot_replication_job(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    job_name: &str,
    repl: &SnapshotReplication,
    source: &ResolvedRepository,
    dest: &ResolvedRepository,
    slot: DateTime<Utc>,
    trigger: ReplicationRunTrigger,
) -> Result<()> {
    // Defensive re-check of the admission rule: two different refs must not
    // resolve to one storage target. Admission skips it when either repository
    // did not exist yet at apply time (#677), so the live pair is checked here.
    if !kopiur_api::validate::replication_destination_differs(&source.backend, &dest.backend) {
        let label = |r: &RepositoryRef| match r.namespace.as_deref() {
            Some(ns) if !ns.is_empty() => format!("{} {ns}/{}", r.kind.kind_str(), r.name),
            _ => format!("{} {}", r.kind.kind_str(), r.name),
        };
        return Err(Error::Validation(
            kopiur_api::ReplicationError::SnapshotReplicationSameStorage {
                source_ref: label(&repl.spec.source_ref),
                destination_ref: label(&repl.spec.destination_ref),
                backend: dest.backend.kind_str().to_string(),
            }
            .to_string(),
        ));
    }
    // Defensive re-check of the admission rule (one validator, two callers): a
    // same-kind static/workload-identity auth mix would leak the static side's
    // env into the workload-identity side's ambient credential chain.
    if let Err(e) = kopiur_api::validate::validate_replication_auth(
        &source.backend,
        &dest.backend,
        kopiur_api::validate::AuthPairKind::Replication,
    ) {
        return Err(Error::Validation(e.to_string()));
    }
    // Two distinct fs repos sharing one in-pod path would render an invalid
    // pod (two volumeMounts at a single mountPath). The webhook denies this at
    // admission; this is the defensive backstop for stored/skew CRs.
    if let Some(path) =
        kopiur_api::validate::replication_filesystem_mount_collision(&source.backend, &dest.backend)
    {
        return Err(Error::Validation(
            kopiur_api::ReplicationError::ReplicationMountPathCollision { path }.to_string(),
        ));
    }
    let work_spec = build_snapshot_replication_work_spec(repl, source, dest, namespace, cr_name)?;

    let mut labels = snapshot_replication_job_labels(cr_name);
    // Pool membership, on the SOURCE repository: `kopia snapshot migrate` reads
    // the source and writes the destination from ONE pod, and a Job carries one
    // pool label, so the source — the side whose read load the cap exists to
    // bound — is the one that owns this run. Keyed off the RESOLVED source
    // identity so a `sourceRef` written without a namespace still lands in that
    // repository's pool rather than a pool of its own.
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::SnapshotReplication,
        &source.repository_ref(),
    ));
    // The slot the run covers, plus WHAT asked for it — the Job outlives the
    // reconcile that made it, and the trigger has to survive with it for the
    // outcome metric to attribute cron vs manual.
    let annotations = run_job_annotations(SNAPSHOT_REPLICATION_SLOT_ANNOTATION, slot, trigger);

    // One migrate pod touches BOTH backends. It runs under the DEDICATED
    // snapshot-replication mover SA/role: this mover creates and deletes
    // Snapshot CRs, verbs the generic mover SA must never hold.
    let mover_identity = io::ensure_snapshot_replication_mover_identity(
        &ctx.client,
        namespace,
        &[&source.backend, &dest.backend],
        &ctx.mover_clusterrole,
        ctx.mover_role_kind.as_str(),
    )
    .await?;
    mover_identity.decorate_labels(&mut labels);

    let (creds_secrets, extra_env) =
        resolve_srepl_creds(ctx, namespace, cr_name, repl, source, dest).await?;

    // A filesystem SOURCE repo needs its volume mounted — READ-ONLY: a
    // replication never writes to its source (migrate opens it read-only; the
    // persisted config/credentials live on the cache emptyDir, not the repo).
    // Derived from the access the mover CONNECTS the source with, never a
    // literal: a read-only mount under a read-write connect fails reads once
    // kopia auto-compacts manifests (see `RepositoryAccess`).
    let repo_volume = io::filesystem_repo_volume(
        &source.backend,
        kopiur_mover::workspec::SnapshotReplicateOp::SOURCE_ACCESS,
    );
    // A filesystem DESTINATION needs its volume mounted read-write — `kopia
    // snapshot migrate` writes the copies into it. Carried in the
    // `source_volume` slot (the Job builder just turns it into a pod
    // volume/mount at the destination's path; the mount-path-collision guard —
    // webhook deny + the spawn-time backstop above — keeps the two paths
    // distinct, so the mounts never fight). Object-store destinations reach
    // the backend over the network.
    let dest_volume = io::filesystem_repo_volume(
        &dest.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    let owner = io::owner_ref_for(repl, "SnapshotReplication")?;

    let resolved_mover = kopiur_api::common::resolve_mover_spec(
        source.mover_defaults.as_ref(),
        repl.spec.mover.as_ref(),
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover
            .ttl_seconds_after_finished
            .or(Some(SNAPSHOT_REPLICATION_JOB_TTL_SECS)),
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
        extra_env,
        annotations,
        // #707 review: the resolved per-run cache volume (see `replication_cache`).
        cache_volume: crate::cache::replication_cache(
            resolved_mover.cache.as_ref(),
            SNAPSHOT_REPLICATION_KOPIA_CACHES,
        )?
        .0,
        scratch_volume: None,
        readiness_exec: None,
    };
    let job = jobs::build_job(&inputs)?;
    io::apply_mover_objects(&ctx.client, namespace, job_name, None, &job).await?;
    Ok(())
}

// --- scheduling kernel (clone of repository_replication's) -------------------

/// Deterministic, ≤52-char, DNS-1123-safe per-slot Job name:
/// `<cr>-srepl-<unix_slot>` (truncate+hash long names, like maintenance).
pub(super) fn snapshot_replication_job_name(cr: &str, slot: DateTime<Utc>) -> String {
    suffixed_job_name(cr, &format!("-srepl-{}", slot.timestamp()))
}

/// The component + instance labels a `SnapshotReplication` mover Job carries —
/// exactly what `replication_run::job_selector` selects on. The instance value
/// is [`kopiur_api::naming::label_value`] of the CR name (#887). Pure.
pub(super) fn snapshot_replication_job_labels(cr_name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            COMPONENT_LABEL.to_string(),
            SNAPSHOT_REPLICATION_COMPONENT.to_string(),
        ),
        (
            SNAPSHOT_REPLICATION_INSTANCE_LABEL.to_string(),
            kopiur_api::naming::label_value(cr_name),
        ),
    ])
}
