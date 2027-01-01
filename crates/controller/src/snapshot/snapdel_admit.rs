//! Admitting a batch-deletion wave against the per-repository and cluster-wide caps.

use k8s_openapi::api::batch::v1::Job;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use kopiur_api::common::RepositoryRef;

use crate::consts::{MANAGED_BY_LABEL, MANAGED_BY_VALUE, OP_LABEL, OP_SNAPSHOT_DELETE_BATCH};
use crate::context::Context;
use crate::error::Result;
use crate::io::ResolvedRepository;

use super::{BatchJobState, job_terminal_state, repo_label};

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
