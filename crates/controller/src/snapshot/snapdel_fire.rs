//! Firing a batch-deletion wave: admit it against the throttle, then build and
//! launch the `snapdel-*` mover Job.

use std::collections::BTreeMap;
use std::sync::Arc;

use k8s_openapi::api::batch::v1::Job;
use kube::api::{ListParams, PostParams};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;
use kopiur_api::common::{RepositoryKind, RepositoryRef};

use kopiur_mover::workspec::{
    MoverOptions, MoverWorkSpec, Operation, SnapshotDeleteBatchOp, SnapshotDeleteItem, TargetRef,
};

use crate::consts::{
    API_VERSION, DELETE_MEMBERS_ANNOTATION, MANAGED_BY_LABEL, MANAGED_BY_VALUE, OP_LABEL,
    OP_SNAPSHOT_DELETE_BATCH,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self, MoverJobInputs};

use super::{
    BATCH_QUIET_WINDOW, BatchFire, BatchJobState, BatchJobView, DeletionRequeue, FireEligibility,
    MAX_BATCH_MEMBERS, PendingMember, batch_fire_decision, batch_job_labels, batch_job_limits,
    batch_job_name, cleared_held_conditions, covered_uids, deletion_requeue, fire_eligible,
    fireable_members, hint_deletion_blocker, job_terminal_state, parse_mass_deletion_ack,
    pending_candidate_namespaces, pending_members, pinned_repo_key, repo_label, repository_connect,
    resolve_terminating_namespaces, schedule_owner_lookup,
};

/// §3: this CR is not enrolled — pick the fireable set for its repository
/// (`pending` minus the covered UIDs: members of LIVE jobs — the no-overlap
/// invariant — plus members of SUCCEEDED jobs awaiting finalizer release, so a
/// second wave never re-enrolls an already-deleted member; FAILED members stay
/// fireable for retry), and either fire a wave (throttle permitting) or requeue.
/// `state` is the store snapshot the classifier used, so the covered set
/// matches the LIST exactly.
#[allow(clippy::too_many_arguments)]
pub(super) async fn fire_batch(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    job_ns: &str,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
    state: &[Arc<Snapshot>],
    views: &[BatchJobView],
) -> Result<Action> {
    use std::sync::atomic::Ordering;
    let key = pinned_repo_key(repo_ref);
    // Resolve which candidate namespaces are terminating BEFORE building the
    // counting set, so each member's plan is evaluated in its real
    // `(ns_terminating, ns_policy)` form. The resolution splits into CONFIRMED
    // (`Ok(true)`) and UNREADABLE (`Err`): ONLY confirmed feeds the plan/count (a
    // retain-cascade member — a `policy-cascade` stamp, or a schedule-cascade
    // Retain — flips to a destructive external delete under `onNamespaceDelete:
    // Delete` only when its namespace is CONFIRMED terminating, so it must then be
    // counted AND become fireable, exactly like an unstamped external child). An
    // unreadable namespace stays retain-form here (C1) — it must not flip a retain
    // child into a destructive delete in a namespace that is NOT being deleted.
    let terminating =
        resolve_terminating_namespaces(ctx, &pending_candidate_namespaces(state, &key)).await;
    // COUNTING set: maximally inclusive (over-count is fail-safe). Confirmed-only
    // for the plan; an unstamped external member in an UNREADABLE namespace still
    // lands here (its plan is `DeleteSnapshot` regardless of ns state) and counts
    // toward the breaker — over-count stays safe.
    let pending = pending_members(
        state,
        &key,
        schedule_owner_lookup(ctx),
        &terminating.confirmed,
        repo.on_namespace_delete,
    );
    // FIRE set: maximally EXCLUSIVE (under-fire is fail-safe). Drop members the
    // count deliberately over-includes — breaker-HELD externals (CRITICAL-1),
    // ns-Orphan-destined peers (IMPORTANT-2) plus any UNREADABLE-namespace peer
    // outright, schedule-owned peers while the schedule store is unsynced
    // (IMPORTANT-3a), and unpinned PEERS (IMPORTANT-4) — BEFORE the no-overlap
    // exclusion. The ns-Orphan exclusion sees `confirmed ∪ unreadable` (an Orphan
    // peer in a terminating-or-unreadable namespace is withheld); the unreadable
    // set additionally withholds ANY peer there, whatever the policy. The ack is
    // parsed exactly as the breaker does; its invalid-value warning is already
    // published by `resolve_breaker` on the external-CR path, so it is not
    // re-emitted here.
    let now = chrono::Utc::now();
    let (ack, _invalid) = parse_mass_deletion_ack(repo.mass_deletion_ack.as_deref(), now);
    let threshold =
        kopiur_api::consts::effective_mass_deletion_threshold(repo.deletion_protection.as_ref());
    let self_uid = backup.uid().unwrap_or_default();
    let orphan_exclusion = terminating.orphan_exclusion();
    let eligible = fire_eligible(
        pending,
        &FireEligibility {
            self_uid: &self_uid,
            threshold,
            ack,
            on_namespace_delete: repo.on_namespace_delete,
            terminating_namespaces: &orphan_exclusion,
            unreadable_namespaces: &terminating.unreadable,
            schedule_synced: ctx.schedule_synced.load(Ordering::Acquire),
        },
    );
    let fireable = fireable_members(eligible, &covered_uids(views));
    if fireable.is_empty() {
        // This CR is not (yet) an eligible member — e.g. its own pending state has
        // not propagated to the store, or every pending member is already in flight.
        // Poll on the live-batch cadence; NEVER release the finalizer here (this
        // CR's kopia delete has not happened).
        return Ok(Action::requeue(deletion_requeue(DeletionRequeue::LiveJob)));
    }
    match batch_fire_decision(
        &fireable,
        chrono::Utc::now(),
        BATCH_QUIET_WINDOW,
        MAX_BATCH_MEMBERS,
    ) {
        BatchFire::Accumulate { retry_in } => Ok(Action::requeue(deletion_requeue(
            DeletionRequeue::Accumulating(retry_in),
        ))),
        BatchFire::Fire(members) => {
            let job_name = batch_job_name(repo_ref, &members);
            match admit_batch(ctx, job_ns, repo_ref, repo, &job_name).await? {
                crate::pool::DeleteVerdict::Park {
                    repo_live,
                    global_live,
                } => {
                    tracing::debug!(
                        backup = %name,
                        repo_live,
                        global_live,
                        "delete batch waiting: delete-Job limit reached; retrying when a batch \
                         finishes"
                    );
                    Ok(Action::requeue(deletion_requeue(
                        DeletionRequeue::Throttled,
                    )))
                }
                // The reservation holds the slot across the create;
                // `launch_batch_job` keeps it for the Job once created, and
                // every other exit releases it by dropping it.
                crate::pool::DeleteVerdict::Admit(reservation) => {
                    launch_batch_job(
                        backup,
                        ctx,
                        api,
                        namespace,
                        name,
                        job_ns,
                        repo_ref,
                        repo,
                        &members,
                        &reservation,
                    )
                    .await
                }
            }
        }
    }
}

/// Admit or park a delete-batch wave (issue #477). Delete batches are capped
/// PER REPOSITORY (`spec.concurrency.maxConcurrentDeleteJobs`, default 1: one
/// batch at a time) and, when `KOPIUR_MAX_CONCURRENT_DELETE_JOBS` is set, across
/// the cluster. Decided under [`crate::pool::DeleteAdmissionLedger`]'s lock, so
/// concurrently reconciling members cannot each LIST "nothing running" and each
/// launch a batch, which is how #477 got ~33 Jobs on one repository.
///
/// The repository's batch Jobs are LISTed HERE, under the repository's
/// admission lock ([`crate::pool::PoolLocks`]), and not taken from the
/// reconcile's earlier LIST: LIST → decide must be one critical section per
/// repository, or a sibling member's newer LIST could retire a created wave's
/// reservation while this pass still judged a list that predates that wave's
/// Job. It costs one more LIST only when a wave is actually ready to fire.
/// The cluster-wide LIST runs only when the global cap is set, so the default
/// install pays nothing more. The lock is released on return, before the
/// caller creates the Job.
pub(super) async fn admit_batch(
    ctx: &Context,
    job_ns: &str,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
    job_name: &str,
) -> Result<crate::pool::DeleteVerdict> {
    let caps = crate::pool::DeleteCaps {
        repo: kopiur_api::consts::effective_max_concurrent_delete_jobs(repo.concurrency.as_ref()),
        global: ctx.max_concurrent_delete_jobs,
    };
    let repo_key = repo_label(repo_ref);
    let _serialized = ctx.delete_admissions.serialize(&repo_key, caps).await;
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), job_ns);
    let views = super::snapdel_jobs::list_repo_batch_jobs(&job_api, repo_ref).await?;
    let mut observed = crate::pool::ObservedPool {
        repo_live: views
            .iter()
            .filter(|v| v.state == BatchJobState::Live)
            .count(),
        global_live: 0,
        seen: views
            .iter()
            .map(|v| crate::pool::job_key(job_ns, &v.name))
            .collect(),
    };
    if ctx.max_concurrent_delete_jobs.is_some() {
        let (live, seen) = cluster_batch_jobs(ctx).await?;
        observed.global_live = live;
        observed.seen.extend(seen);
    }
    Ok(ctx.delete_admissions.admit(
        &repo_key,
        &crate::pool::job_key(job_ns, job_name),
        &observed,
        caps,
    ))
}

/// Every batch delete Job in the watch scope: how many are LIVE, and the
/// `namespace/name` key of each (live or not) for the ledger's sweep. A quorum
/// read (no `resourceVersion`): the ledger relies on the next LIST seeing a
/// just-created Job.
pub(super) async fn cluster_batch_jobs(
    ctx: &Context,
) -> Result<(usize, std::collections::BTreeSet<String>)> {
    let selector =
        format!("{MANAGED_BY_LABEL}={MANAGED_BY_VALUE},{OP_LABEL}={OP_SNAPSHOT_DELETE_BATCH}");
    let job_api: Api<Job> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let jobs = job_api
        .list(&ListParams::default().labels(&selector))
        .await?
        .items;
    let live = jobs
        .iter()
        .filter(|j| job_terminal_state(j).is_none())
        .count();
    let seen = jobs
        .iter()
        .map(|j| crate::pool::job_key(&j.namespace().unwrap_or_default(), &j.name_any()))
        .collect();
    Ok((live, seen))
}

/// Build (§2) and CREATE the batch delete Job for `members`, then move THIS CR to
/// `Deleting` (clearing a prior `DeletionHeld` in the same patch) and poll. A 409
/// `AlreadyExists` means a sibling reconcile already CREATEd the same-named Job
/// (deterministic member-set name) — NEVER SSA-force over it (that could rewrite a
/// live Job's delete-members annotation); poll instead.
#[allow(clippy::too_many_arguments)]
pub(super) async fn launch_batch_job(
    backup: &Snapshot,
    ctx: &Context,
    api: &Api<Snapshot>,
    namespace: &str,
    name: &str,
    job_ns: &str,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
    members: &[PendingMember],
    reservation: &crate::pool::AdmissionGuard,
) -> Result<Action> {
    let job_name = batch_job_name(repo_ref, members);
    let job = build_batch_job(
        ctx, job_ns, &job_name, repo_ref, repo, members, namespace, name,
    )
    .await?;
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), job_ns);
    match job_api.create(&PostParams::default(), &job).await {
        // The Job exists: its slot stays reserved until a LIST shows it, even
        // if the status patch below fails.
        Ok(_) => reservation.created(),
        Err(kube::Error::Api(e)) if e.code == 409 => {
            return Ok(Action::requeue(deletion_requeue(DeletionRequeue::LiveJob)));
        }
        Err(e) => return Err(Error::Kube(e)),
    }
    // Move THIS CR to Deleting; if it was HELD by the breaker (now proceeding on an
    // acknowledged wave), clear `DeletionHeld=False` in the SAME patch.
    let mut deleting = serde_json::json!({ "phase": "Deleting" });
    if let Some(conds) = cleared_held_conditions(backup) {
        deleting["conditions"] = serde_json::to_value(&conds).unwrap_or_default();
    }
    io::patch_status(api, name, deleting).await?;
    tracing::info!(
        backup = %name,
        job = %job_name,
        members = members.len(),
        job_namespace = %job_ns,
        "created SnapshotDeleteBatch Job"
    );
    Ok(Action::requeue(deletion_requeue(DeletionRequeue::LiveJob)))
}

/// §2 batch Job construction. Mirrors the retired per-CR delete Job's semantics
/// N-at-a-time: pin-first repository resolution (done by the caller), projection
/// HARDCODED OFF (the batch runs where the repository's canonical Secret already
/// lives), the repository's `moverDefaults` inheritance, and RBAC minting — but
/// with per-member items, NO `ttlSecondsAfterFinished` (explicit reaping), the
/// sorted-UID members annotation, and an ownerRef ONLY for a namespaced
/// `Repository` (labels + the reaper stand in for a `ClusterRepository`; see the
/// strip below), and the repository's effective kopia cache (#582,
/// [`crate::cache::snapdel_cache_plan`]).
///
/// `src_namespace`/`src_name` are the TRIGGERING CR's coordinates, used only to
/// enrich a credentials-resolution error with the stuck-finalizer escape hatch.
#[allow(clippy::too_many_arguments)]
pub(super) async fn build_batch_job(
    ctx: &Context,
    job_ns: &str,
    job_name: &str,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
    members: &[PendingMember],
    src_namespace: &str,
    src_name: &str,
) -> Result<Job> {
    let items: Vec<SnapshotDeleteItem> = members
        .iter()
        .map(|m| SnapshotDeleteItem {
            snapshot_id: m.snapshot_id.clone(),
            anchor: m.anchor.clone(),
            owned_elsewhere: m.owned_elsewhere.clone(),
        })
        .collect();
    // The repository CR. It owns the dedicated persistent cache PVC for either kind
    // (Kubernetes GC lets a namespaced dependent name a cluster-scoped owner; only
    // the reverse, a cluster-scoped dependent with a namespaced owner, is invalid).
    // The batch JOB keeps it only for a namespaced Repository: for a
    // ClusterRepository it is stripped below and the Job is reaped by label + the
    // explicit reaper, which is what every placement relies on anyway.
    let owner = repo.owner_ref.clone();
    // Creds in the placement namespace with projection HARDCODED OFF (same
    // rationale as the retired cross-namespace path): the batch runs at the
    // repository's home, where its canonical Secret already lives, so no copy is
    // needed — and projecting would mint one owned by a possibly cluster-scoped
    // repository CR (an un-GC'able leak). Enrich a credentials error with the
    // stuck-finalizer escape hatch, exactly as the retired path did.
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        job_ns,
        &io::CredsPrefix::snapshot_delete_batch(job_name),
        &owner,
        repo,
        false,
        repo_ref.kind.kind_str(),
        &repo_ref.name,
    )
    .await
    .map_err(|e| hint_deletion_blocker(e, src_namespace, src_name))?;
    if creds.projected > 0 {
        ctx.metrics.inc_secrets_projected(job_ns, creds.projected);
    }
    let creds_secrets = io::repo_creds(creds.names, &repo.encryption);
    // #582: honor the repository's `moverDefaults.cache` (volume AND budgets). A
    // delete loads the repository index like a backup does, so an always-emptyDir
    // cache re-downloaded the whole index on every batch Job.
    let effective_cache = crate::cache::effective_cache(repo, None);
    let cache_plan = crate::cache::snapdel_cache_plan(
        effective_cache.as_ref(),
        kopiur_api::consts::effective_max_concurrent_delete_jobs(repo.concurrency.as_ref()),
        &crate::naming::snapdel_cache_pvc_name(repo_ref),
    );
    let resolved_volume =
        crate::cache::resolve_snapdel_cache_volume(ctx, job_ns, owner.clone(), &cache_plan).await?;
    let cache_tuning = crate::cache::tuning_of(&crate::cache::cache_budgets_for_volume(
        effective_cache.as_ref(),
        &resolved_volume,
    )?);
    let cache_volume = resolved_volume.volume;
    let work_spec = MoverWorkSpec {
        version: 1,
        operation: Operation::SnapshotDeleteBatch(SnapshotDeleteBatchOp { items }),
        // Identity only satisfies the work-spec SHAPE — a batch deletes by manifest
        // id (+ per-item anchor), never by identity — so the FIRST member's pinned
        // identity (its anchor) is a correct, representative value.
        identity: batch_identity(members),
        repository: repository_connect(repo)?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            // The reporter is selected mover-side (log-only); no /status RBAC.
            kind: "SnapshotDeleteBatch".to_string(),
            name: job_name.to_string(),
            namespace: job_ns.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: cache_tuning,
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    };
    // Annotation: the SORTED member UID set — the single source of truth for
    // "which Snapshots".
    let mut labels = batch_job_labels(repo_ref);
    let mut uids: Vec<&str> = members.iter().map(|m| m.uid.as_str()).collect();
    uids.sort_unstable();
    let annotations = BTreeMap::from([(DELETE_MEMBERS_ANNOTATION.to_string(), uids.join(","))]);
    let repo_volume = io::filesystem_repo_volume(
        &repo.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );
    // Inherit the repository's moverDefaults (security context, placement) so the
    // batch can reach a filesystem/NFS repo on a non-65532-owned directory.
    let resolved_mover = kopiur_api::common::resolve_mover(
        repo.mover_defaults.as_ref(),
        None,
        None,
        None,
        None,
        None,
    );
    let limits = batch_job_limits();
    let mover_identity = io::ensure_mover_identity(
        &ctx.client,
        job_ns,
        &[&repo.backend],
        ctx.mover_service_account.as_deref(),
        ctx.mover_role_kind.as_str(),
        &ctx.mover_clusterrole,
    )
    .await?;
    mover_identity.decorate_labels(&mut labels);
    let inputs = MoverJobInputs {
        name: job_name,
        namespace: job_ns,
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
    let mut job = jobs::build_job(&inputs)?;
    // ClusterRepository: the Job carries no ownerRef and is reaped by label + the
    // explicit reaper instead (the reaper is the only cleanup for every placement).
    if repo_ref.kind == RepositoryKind::ClusterRepository {
        job.metadata.owner_references = None;
    }
    Ok(job)
}

/// The work-spec identity for a batch Job, taken from the FIRST member's pinned
/// anchor (source path + recorded username/hostname). Shape-only: a batch deletes
/// by manifest id, so this never drives a kopia connect — it satisfies the
/// `MoverWorkSpec` shape with a real, representative identity.
pub(super) fn batch_identity(
    members: &[PendingMember],
) -> kopiur_mover::workspec::ResolvedIdentity {
    let anchor = members.first().map(|m| &m.anchor);
    kopiur_mover::workspec::ResolvedIdentity {
        username: anchor.and_then(|a| a.username.clone()).unwrap_or_default(),
        hostname: anchor.and_then(|a| a.hostname.clone()).unwrap_or_default(),
        source_path: anchor.map(|a| a.source_path.clone()).unwrap_or_default(),
    }
}
