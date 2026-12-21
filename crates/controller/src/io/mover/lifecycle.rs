//! A mover run's objects: applying the `Job` (+ bootstrap result `ConfigMap`),
//! deleting a run, and reaping a legacy pre-UID-suffix bootstrap Job.

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::Api;
use kube::api::DeleteParams;

use crate::error::Result;
use crate::io::apply;

/// Apply a mover run's objects (server-side): the `Job` (which carries the
/// work spec inline in its pod env) and, for bootstrap/probe runs only, the
/// result `ConfigMap` the mover PATCHes its outcome into. Everything carries
/// the owner reference so GC reaps it with the CR (§4.10); the Job's
/// `ttlSecondsAfterFinished` handles the interim.
pub async fn apply_mover_objects(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    result_config_map: Option<&ConfigMap>,
    job: &Job,
) -> Result<()> {
    if let Some(config_map) = result_config_map {
        let cm_api: Api<ConfigMap> = Api::namespaced(client.clone(), namespace);
        apply(&cm_api, name, config_map).await?;
    }
    let job_api: Api<Job> = Api::namespaced(client.clone(), namespace);
    apply(&job_api, name, job).await?;
    Ok(())
}

/// Delete the same-named `ConfigMap` of a mover run, tolerating a 404 (owner
/// GC or an earlier pass may have won). Today that ConfigMap exists only for
/// bootstrap/probe runs (the result channel); for every other run kind this is
/// a no-op 404 in the steady state, and cleans up the LEGACY per-run work-spec
/// ConfigMap left by operator versions that mounted the spec instead of
/// embedding it in the Job env.
pub async fn delete_work_spec_cm(
    client: &kube::Client,
    namespace: &str,
    job_name: &str,
) -> Result<()> {
    let cm_api: Api<ConfigMap> = Api::namespaced(client.clone(), namespace);
    crate::io::delete_if_present(&cm_api, job_name, &DeleteParams::default()).await
}

/// Delete a mover run being consumed: the Job (background propagation, so its
/// pods are reaped too) AND its same-named `ConfigMap` (the bootstrap result
/// channel, or a legacy work-spec leftover), both tolerating a 404 (the kube
/// TTL controller may have reaped the Job first). Only for runs observed
/// terminal or being force-failed.
///
/// Propagates non-404 errors: the bootstrap/probe consumers rely on the delete
/// for their consume-exactly-once semantics, so a failure there must requeue.
pub async fn delete_mover_run(
    client: &kube::Client,
    namespace: &str,
    job_name: &str,
) -> Result<()> {
    delete_mover_run_with(client, namespace, job_name, &DeleteParams::background()).await
}

/// Which discovery (bootstrap / catalog-scan) Job name is live for repository
/// `repo` in `namespace` (#547): the pre-#547 uncapped name when a Job by that name
/// still exists (an upgrade landed mid-run: finish, read and recycle THAT Job and
/// its result ConfigMap), else the current capped
/// [`crate::naming::discovery_job_name`]. The common case (repository names under
/// 48 characters) has no legacy name and costs no extra GET.
pub async fn discovery_job_name_in_use(
    client: &kube::Client,
    namespace: &str,
    repo: &str,
) -> Result<String> {
    let current = crate::naming::discovery_job_name(repo);
    let legacy = crate::naming::legacy_discovery_job_name(repo);
    job_name_in_use(client, namespace, (current, legacy)).await
}

/// Which of a by-name Job's two names is live: `legacy` when a Job of that name
/// exists in `namespace` (an in-flight Job from before a name cap, to be
/// adopted, never duplicated), else `current`. The ONE resolution behind every
/// upgrade path built on [`crate::naming::job_names`]; a `None` legacy (the
/// common case, every name that already fit) costs no GET.
pub async fn job_name_in_use(
    client: &kube::Client,
    namespace: &str,
    (current, legacy): (String, Option<String>),
) -> Result<String> {
    if let Some(legacy) = legacy {
        let job_api: Api<Job> = Api::namespaced(client.clone(), namespace);
        if job_api.get_opt(&legacy).await?.is_some() {
            return Ok(legacy);
        }
    }
    Ok(current)
}

async fn delete_mover_run_with(
    client: &kube::Client,
    namespace: &str,
    job_name: &str,
    dp: &DeleteParams,
) -> Result<()> {
    let job_api: Api<Job> = Api::namespaced(client.clone(), namespace);
    crate::io::delete_if_present(&job_api, job_name, dp).await?;
    delete_work_spec_cm(client, namespace, job_name).await
}

/// What one pass of the `{name}-bootstrap` → `{name}-discovery` upgrade reap
/// must do, decided purely from the observed legacy Job. The reap uses
/// FOREGROUND deletion precisely so this decision can key on plain visibility:
/// a foreground-deleting Job stays readable (deletionTimestamp set) until every
/// pod it owns is fully gone, so "the Job is still visible" is exactly "a
/// legacy mover pod may still be running".
#[derive(Debug, PartialEq, Eq)]
pub enum LegacyReapStep {
    /// Legacy Job present and not yet deleting: start a foreground delete,
    /// then wait — the successor must not be created this pass.
    StartDelete,
    /// A foreground delete is already in flight (deletionTimestamp set); its
    /// pod may still be terminating. Keep waiting.
    AwaitGone,
    /// No legacy Job of OURS remains: safe to create the renamed successor.
    Clear,
}

/// Pure decision for [`legacy_bootstrap_cleared`]; split out so the
/// no-mover-overlap invariant is unit-testable without a cluster.
///
/// `owner_uid` scopes the reap to Jobs actually owned by the reconciled
/// repository: every operator version that could have created the legacy Job
/// stamped it with the CR's CONTROLLER `OwnerReference` (`owner_ref_for`,
/// `controller: true` — that is how GC ties the Job to the CR), so the match
/// requires the controller flag, not just the UID. A Job that merely COLLIDES
/// on the name — a user's unrelated `{name}-bootstrap`, including one carrying
/// a NON-controller ownerRef to this repository purely for GC-with-the-CR —
/// is `Clear`: never deleted, never waited on (the successor's `-discovery`
/// name cannot collide with it).
pub fn legacy_reap_step(legacy: Option<&Job>, owner_uid: &str) -> LegacyReapStep {
    let owned = |job: &Job| {
        job.metadata
            .owner_references
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|or| or.uid == owner_uid && or.controller == Some(true))
    };
    match legacy {
        None => LegacyReapStep::Clear,
        Some(job) if !owned(job) => LegacyReapStep::Clear,
        Some(job) => match job.metadata.deletion_timestamp {
            None => LegacyReapStep::StartDelete,
            Some(_) => LegacyReapStep::AwaitGone,
        },
    }
}

/// Upgrade shim for the `{name}-bootstrap` → `{name}-discovery` Job rename:
/// reap a previous operator version's Job before its renamed successor is
/// created. Returns `true` when the caller may proceed to create the
/// successor; `false` means a legacy Job (and possibly its pod) still exists —
/// requeue shortly and retry, so two mover pods never touch the same
/// repository concurrently mid-upgrade. Only a Job whose `ownerReferences`
/// carry `owner_uid` (the reconciled CR's UID) is treated as the legacy mover;
/// a name-colliding foreign Job is left untouched. Removable once no supported
/// upgrade path predates the rename.
pub async fn legacy_bootstrap_cleared(
    client: &kube::Client,
    namespace: &str,
    repo_name: &str,
    owner_uid: &str,
) -> Result<bool> {
    let job_api: Api<Job> = Api::namespaced(client.clone(), namespace);
    let legacy_job = format!("{repo_name}-bootstrap");
    match legacy_reap_step(job_api.get_opt(&legacy_job).await?.as_ref(), owner_uid) {
        LegacyReapStep::StartDelete => {
            tracing::info!(
                repository = %repo_name,
                job = %legacy_job,
                "deleting the legacy bootstrap Job before creating the discovery Job"
            );
            delete_mover_run_with(client, namespace, &legacy_job, &DeleteParams::foreground())
                .await?;
            Ok(false)
        }
        LegacyReapStep::AwaitGone => {
            tracing::debug!(
                repository = %repo_name,
                job = %legacy_job,
                "waiting for the legacy bootstrap Job to be deleted"
            );
            Ok(false)
        }
        LegacyReapStep::Clear => Ok(true),
    }
}
