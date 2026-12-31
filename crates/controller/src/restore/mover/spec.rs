//! Assembling the restore mover's work spec and Job: the kopia restore
//! operation (flags, paths, the stale-id heal anchor, a stream destination),
//! the cache volume, the RWO co-location of the mover, and the Job inputs.

use super::*;

/// Build the restore mover Job for this dispatch, on the fully-merged
/// `resolved_mover` (the same values the privileged gate ran on). Resolves the
/// cache volume (a persistent cache PVC is owned by this Restore) and the
/// mover's placement along the way; the caller applies the result.
pub(super) async fn build_restore_job(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
    resolved_mover: &kopiur_api::common::ResolvedMover,
    mover_identity: &io::MoverRunIdentity,
    owner: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    creds_secrets: Vec<jobs::CredsEnvFrom>,
) -> Result<k8s_openapi::api::batch::v1::Job> {
    let (ctx, restore, namespace, mover_ns, job_name) =
        (l.ctx, l.restore, l.namespace, l.mover_ns, l.job_name);
    let target_path = "/restore".to_string();
    // Effective cache config (repository cacheDefaults overlaid by this restore's
    // mover.cache, ADR §3.1) drives both the connect budgets and the cache volume.
    let effective_cache = crate::cache::effective_cache(
        repo,
        restore.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
    );
    // Stable anchors so the mover can heal a stale pinned id (kopia rewrites the
    // manifest id on pin). Only meaningful for a concrete id; a Resolve selector
    // lists fresh in-Job, so it carries no anchor.
    let anchor = match l.selection {
        RestoreSelection::Snapshot(id) => {
            anchor::restore_source_anchor(ctx, restore, namespace, l.dispatch.pinned, id).await
        }
        RestoreSelection::Resolve(_) => SnapshotAnchor::default(),
    };
    let mut work_spec = restore_work_spec(l, repo, anchor, &target_path)?;
    let repo_volume = restore_repo_volume(&work_spec.operation, &repo.backend);
    // Resolve the cache VOLUME; a persistent cache PVC is owned by this Restore.
    let (cache_claim, cache_owner) =
        restore_cache_claim(&l.dispatch.site, &owner, namespace, job_name);
    let resolved_volume = crate::cache::resolve_cache_volume(
        ctx,
        mover_ns,
        cache_owner,
        &cache_claim,
        effective_cache.as_ref(),
    )
    .await?;
    work_spec.cache = crate::cache::tuning_of(&crate::cache::cache_budgets_for_volume(
        effective_cache.as_ref(),
        &resolved_volume,
    )?);
    let cache_volume = resolved_volume.volume;
    let (mover_affinity, mover_tolerations) = restore_mover_placement(l, resolved_mover).await?;
    let inputs = MoverJobInputs {
        name: job_name,
        namespace: mover_ns,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        limits: {
            let mut limits = restore_job_limits(restore);
            if limits.ttl_seconds_after_finished.is_none() {
                limits.ttl_seconds_after_finished = resolved_mover.ttl_seconds_after_finished;
            }
            limits
        },
        resources: resolved_mover.resources.clone(),
        // The fully-merged contexts (hardened ⊂ moverDefaults ⊂ recipe) — the same
        // values the privileged gate ran on.
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: mover_tolerations,
        affinity: mover_affinity,
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels: restore_job_labels(repo, mover_identity),
        // Restore writes INTO the target PVC, mounted read-write at /restore.
        // A stream destination mounts nothing — the bytes go straight from kopia
        // into an exec stdin, never touching a filesystem.
        source_volume: l
            .dispatch
            .pvc()
            .map(|pvc| VolumeMountSpec::pvc(pvc, target_path, false)),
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
    // In the operator namespace the Restore cannot own the Job: mark it instead.
    if let io::RestoreSite::Central { .. } = l.dispatch.site {
        let restore_uid = restore.uid().unwrap_or_default();
        io::mark_central_restore(&mut job.metadata, namespace, l.name, &restore_uid);
    }
    Ok(job)
}

/// The restore mover Job's labels: the restore op, the run identity's, and its
/// repository pool membership.
fn restore_job_labels(
    repo: &ResolvedRepository,
    mover_identity: &io::MoverRunIdentity,
) -> std::collections::BTreeMap<String, String> {
    let mut labels = io::child_labels(&[(crate::consts::OP_LABEL, crate::consts::OP_RESTORE)]);
    mover_identity.decorate_labels(&mut labels);
    // Pool membership: a restore mover counts toward its repository's
    // `spec.concurrency.maxConcurrentJobs`. Keyed off the RESOLVED
    // repository identity — a restore often has no `spec.repository`
    // at all (it derives one from a Snapshot or a policy), so the
    // resolution is the only ref guaranteed to be normalized, and a
    // denormalized one would split the repository's pool.
    labels.extend(crate::pool::repo_pool_label(
        crate::pool::MoverJobKind::Restore,
        &repo.repository_ref(),
    ));
    labels
}

/// The mover work spec for this dispatch. The cache budgets are left at their
/// defaults: they need the cache volume's capacity, known only once the volume
/// is resolved (a persistent claim's LIVE size, #613), and the caller fills
/// them in then.
fn restore_work_spec(
    l: &Launch<'_>,
    repo: &ResolvedRepository,
    anchor: SnapshotAnchor,
    target_path: &str,
) -> Result<MoverWorkSpec> {
    let (restore, namespace) = (l.restore, l.namespace);
    let identity = MoverIdentity {
        username: "restore".into(),
        hostname: namespace.to_string(),
        source_path: target_path.to_string(),
    };
    // Carry the Restore CRD's options (ADR §4.6, M2 flag sweep) through to the
    // mover so kopia honors them. `None` lets kopia use its defaults.
    let flags = restore_flags(&restore.spec.options);
    Ok(MoverWorkSpec {
        version: 2,
        // `restore_operation` puts a path selection on `Operation::PartialRestore`
        // (#704 review): an older pinned mover rejects that variant instead of
        // ignoring `paths` and restoring the WHOLE snapshot over a live volume.
        operation: kopiur_mover::workspec::restore_operation(RestoreOp {
            // A stream destination replaces the filesystem write entirely: the
            // mover reads ONE virtual file out of the snapshot and pipes it into a
            // command's stdin, so `target_path` below is inert for it.
            stdout: match l.dispatch.destination {
                RestoreDestination::Pvc(_) => None,
                RestoreDestination::Stream(t) => Some(stream_exec_spec(namespace, t)),
            },
            source: l.selection.clone(),
            target_path: target_path.to_string(),
            anchor,
            ignore_permission_errors: flags.ignore_permission_errors,
            write_files_atomically: flags.write_files_atomically,
            parallel: flags.parallel,
            write_sparse_files: flags.write_sparse_files,
            skip_owners: flags.skip_owners,
            skip_permissions: flags.skip_permissions,
            skip_times: flags.skip_times,
            overwrite_files: flags.overwrite_files,
            overwrite_directories: flags.overwrite_directories,
            overwrite_symlinks: flags.overwrite_symlinks,
            ignore_errors: flags.ignore_errors,
            skip_existing: flags.skip_existing,
            delete_extra: flags.delete_extra,
            paths: restore_paths(&restore.spec.selection),
            repository: Some(repo.repository_ref()),
        }),
        identity,
        repository: restore_connect(repo)?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "Restore".to_string(),
            name: l.name.to_string(),
            namespace: namespace.to_string(),
            // #443: a fanned-out populate nests every status write under
            // `status.claims.<pvc>` (and omits `phase`, which the controller
            // owns). Without it N concurrent movers would clobber ONE
            // top-level `status.resolved`, and a claim could be handed the
            // snapshot a SIBLING's mover pinned.
            claim_key: l.dispatch.claim_key.map(str::to_string),
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        // The budgets need the cache volume's capacity, known only once the volume is
        // resolved (a persistent claim's LIVE size, #613); filled in by the caller.
        cache: kopiur_kopia::CacheTuning::default(),
        // Repo throttle applies to restore too (§13(e)).
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    })
}

/// **Pure.** The stream-exec half of a stream restore: the workload pod, the
/// container and command whose stdin receives the ONE virtual file `file_name`.
fn stream_exec_spec(
    namespace: &str,
    t: &kopiur_api::restore::StreamExecTarget,
) -> kopiur_mover::workspec::StreamExecSpec {
    kopiur_mover::workspec::StreamExecSpec {
        namespace: namespace.to_string(),
        pod_selector: kopiur_api::expand::label_selector_string(&t.workload_exec.pod_selector),
        container: t.workload_exec.container.clone(),
        command: t.workload_exec.command.clone(),
        file_name: t.file_name.clone(),
        timeout_seconds: t
            .workload_exec
            .timeout
            .as_deref()
            .and_then(kopiur_api::duration::parse_go_duration)
            .map(|d| d.as_secs())
            .unwrap_or(kopiur_api::consts::DEFAULT_STREAM_TIMEOUT_SECS),
    }
}

/// RWO Multi-Attach avoidance for the restore DESTINATION PVC: when restoring into
/// an existing ReadWriteOnce PVC held by a running app pod, pin the restore mover to
/// that node so the kubelet can attach the volume (a freshly-created `target.pvc`
/// has no holder → no pin). The resolved `sourceColocation` mode (default `Auto`)
/// decides. RWO multi-attach fix.
async fn restore_mover_placement(
    l: &Launch<'_>,
    resolved_mover: &kopiur_api::common::ResolvedMover,
) -> Result<(
    Option<k8s_openapi::api::core::v1::Affinity>,
    Option<Vec<k8s_openapi::api::core::v1::Toleration>>,
)> {
    // Exhaustive over the outcome (no `_ =>`, #382 M5): the target PVC was
    // just ensured above (or is the user's own `pvcRef`, which may still be
    // provisioning), so a 404 here is a race — keep the transient
    // MissingDependency retry, never the Snapshot-side terminal machinery
    // (Restore's parking precedent, `waitTimeout`/`onMissing`, is about
    // snapshots, not PVCs).
    // Colocation places the mover next to the PVC it writes. A stream
    // destination has no PVC to be near, so there is nothing to colocate on —
    // yield the recipe's own affinity/tolerations unchanged.
    let Some(target_pvc) = l.dispatch.pvc() else {
        return Ok((
            resolved_mover.affinity.clone(),
            resolved_mover.tolerations.clone(),
        ));
    };
    let decision = match io::resolve_source_colocation(
        &l.ctx.client,
        l.mover_ns,
        target_pvc,
        resolved_mover.source_colocation,
    )
    .await?
    {
        io::ColocationOutcome::Resolved(decision) => decision,
        io::ColocationOutcome::SourcePvcAbsent {
            namespace: pvc_ns,
            name: pvc_name,
        } => return Err(restore_target_pvc_race_error(&pvc_ns, &pvc_name)),
    };
    io::apply_colocation(
        decision,
        resolved_mover.affinity.clone(),
        resolved_mover.tolerations.clone(),
    )
}

/// The persistent cache claim a restore mover Job mounts when its cache is
/// `mode: Persistent`: its name, and the `Restore` as its owner. One claim for
/// each mover Job, beside the mover, because a pod can only mount a PVC of its
/// own namespace:
///
/// - **In-namespace**: `kopiur-cache-<job>`, owner-referenced to the `Restore`.
/// - **Central**: [`io::central_cache_pvc_name`] in the operator namespace,
///   marked with the `Restore`'s UID and deleted by its central cleanup
///   finalizer.
pub(in crate::restore) fn restore_cache_claim(
    site: &io::RestoreSite,
    restore: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    namespace: &str,
    job_name: &str,
) -> (String, io::CachePvcOwner) {
    match site {
        io::RestoreSite::InNamespace => (
            format!("kopiur-cache-{job_name}"),
            io::CachePvcOwner::Reference(restore.clone()),
        ),
        io::RestoreSite::Central { .. } => (
            io::central_cache_pvc_name(&restore.name, &restore.uid, job_name),
            io::CachePvcOwner::Central {
                kind: io::CentralCacheOwnerKind::Restore,
                namespace: namespace.to_string(),
                name: restore.name.clone(),
                uid: restore.uid.clone(),
            },
        ),
    }
}

/// The `Restore` CRD's kopia restore behavior knobs (ADR §4.6, M2 flag sweep),
/// carried through to the mover work-spec's `RestoreOp`.
pub(in crate::restore) struct RestoreFlags {
    pub(in crate::restore) ignore_permission_errors: Option<bool>,
    pub(in crate::restore) write_files_atomically: Option<bool>,
    pub(in crate::restore) parallel: Option<u32>,
    pub(in crate::restore) write_sparse_files: Option<bool>,
    pub(in crate::restore) skip_owners: Option<bool>,
    pub(in crate::restore) skip_permissions: Option<bool>,
    pub(in crate::restore) skip_times: Option<bool>,
    pub(in crate::restore) overwrite_files: Option<bool>,
    pub(in crate::restore) overwrite_directories: Option<bool>,
    pub(in crate::restore) overwrite_symlinks: Option<bool>,
    pub(in crate::restore) ignore_errors: Option<bool>,
    pub(in crate::restore) skip_existing: Option<bool>,
    pub(in crate::restore) delete_extra: bool,
}

/// Map `Restore.spec.options` onto the mover work-spec's restore flags. Pure so
/// it is unit-testable without a cluster — the regression guard for the M2 gap
/// sweep's bug class: plumbing that exists end-to-end (CRD field → workspec →
/// kopia client) but the controller never reads the field (`enableFileDeletion`
/// was exactly this: settable via CRD/CLI/migrate, consumed by nothing, so a
/// user's "exact mirror" restore was silently additive). An absent `options`
/// block maps every field to its all-`None`/`false` zero value, reproducing
/// today's argv exactly.
pub(in crate::restore) fn restore_flags(
    options: &Option<kopiur_api::restore::RestoreOptions>,
) -> RestoreFlags {
    let o = options.clone().unwrap_or_default();
    RestoreFlags {
        ignore_permission_errors: o.ignore_permission_errors,
        write_files_atomically: o.write_files_atomically,
        parallel: o.parallel,
        write_sparse_files: o.write_sparse_files,
        skip_owners: o.skip_owners,
        skip_permissions: o.skip_permissions,
        skip_times: o.skip_times,
        overwrite_files: o.overwrite_files,
        overwrite_directories: o.overwrite_directories,
        overwrite_symlinks: o.overwrite_symlinks,
        ignore_errors: o.ignore_errors,
        skip_existing: o.skip_existing,
        delete_extra: o.enable_file_deletion,
    }
}

/// Map `Restore.spec.selection` onto the mover work-spec's `paths` (#689).
/// Absent ⇒ empty ⇒ the mover restores the whole snapshot root, exactly as
/// before partial restore existed. Pure so the CRD-field → work-spec glue is
/// unit-tested: the same "settable but consumed by nothing" bug class
/// [`restore_flags`] guards, where a dropped selection would silently turn a
/// one-file restore into a FULL in-place restore of a live PVC.
pub(in crate::restore) fn restore_paths(
    selection: &Option<kopiur_api::restore::PathSelection>,
) -> Vec<String> {
    selection
        .as_ref()
        .map(|s| s.paths.clone())
        .unwrap_or_default()
}

/// Mover `Job` limits from the restore's `failurePolicy`, falling back to ADR
/// defaults. Mirrors `snapshot::job_limits`; TTL stays unset so the one-Job-per-CR is
/// reaped by owner-reference GC when the `Restore` is deleted.
fn restore_job_limits(restore: &Restore) -> JobLimits {
    match &restore.spec.failure_policy {
        Some(fp) => JobLimits {
            backoff_limit: fp.backoff_limit.unwrap_or(2),
            active_deadline_seconds: fp.active_deadline_seconds,
            ..JobLimits::default()
        },
        None => JobLimits::default(),
    }
}
