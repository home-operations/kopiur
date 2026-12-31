//! Driving one `Snapshot` through the batched deletion of a repository behind a kopia
//! server. The waves are the ones direct storage gets ([`super::fire_batch`]); what
//! differs is that every member has an outcome of its own ([`super::server_disposition`]),
//! and that some snapshots must not be touched at all.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::{DeleteParams, ListParams};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryRef;
use kopiur_api::repository::{RepositoryRoute, ServerAccess};
use kopiur_mover::batch_delete::BatchDeleteResult;
use kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;

use super::{
    BatchJobState, BatchJobView, DeletionRequeue, JobReport, KEPT_RETRY, KeepReason, Kept,
    MemberVerdict, ServerDisposition, ServerJobView, ServerReap, batch_job_selector, belongs_to,
    deletion_requeue, existing_conditions, finalizer_holding_snapshot_uids,
    finished_batch_job_keys, fire_batch, hold_undeleted, kept_for, list_repo_batch_jobs,
    recorded_as_deleted, report_retry, server_covered_uids, server_disposition,
    server_reap_targets, verdict_conditions,
};
use crate::consts::SNAPSHOT_CLEANUP_FINALIZER;
use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::metrics::{BatchJobOutcome, BatchMemberOutcome, SnapshotDeletionOutcome};
use crate::server_access::KopiaWrites;

/// How old a result without its Job must be to count as left behind. The result is
/// created just before the Job, so a young one may still be waiting for it.
const ORPHANED_REPORT_AGE_SECS: i64 = 120;

/// One deleting `Snapshot`, and the server its kopia snapshot is on.
pub(super) struct ServerDeletion<'a> {
    pub(super) ctx: &'a Context,
    pub(super) api: &'a Api<Snapshot>,
    pub(super) backup: &'a Snapshot,
    pub(super) namespace: &'a str,
    pub(super) name: &'a str,
    /// Where the repository's batch Jobs run.
    pub(super) job_ns: &'a str,
    pub(super) repo_ref: &'a RepositoryRef,
    pub(super) repo: &'a ResolvedRepository,
    pub(super) server: &'a ServerAccess,
}

/// LIST the repository's batch Jobs with their reports, write down and reap what is
/// finished, then act on what they say about THIS CR: let it go, keep it with a reason,
/// wait, or enroll it in a new wave.
pub(super) async fn dispatch_server_batch(
    d: &ServerDeletion<'_>,
    state: &[Arc<Snapshot>],
) -> Result<Action> {
    let views = server_job_views(d).await?;
    let jobs: Vec<BatchJobView> = views.iter().map(|v| v.job.clone()).collect();
    d.ctx
        .delete_admissions
        .finished(&finished_batch_job_keys(d.job_ns, &jobs));
    let reaped = reap_server_jobs(d, &views, state).await;
    let (now, uid) = (Utc::now(), d.backup.uid().unwrap_or_default());
    match server_disposition(&uid, &views) {
        ServerDisposition::Live => {
            return Ok(Action::requeue(deletion_requeue(DeletionRequeue::LiveJob)));
        }
        ServerDisposition::Finished { verdict, at } => match verdict {
            MemberVerdict::Settled { .. } => {
                return release_deleted(d.ctx, d.api, d.backup, d.namespace).await;
            }
            MemberVerdict::Retry { class } => {
                if let Some(refusal) = d.repo.refused {
                    let reason = KeepReason::NoConnection(refusal);
                    return hold_undeleted(d.ctx, d.api, reason, None, d.kept(d.backup)).await;
                }
                if class.is_none() {
                    // It may not even have connected. Until the repository finds out why,
                    // it says `Ready` and the runs go on failing.
                    io::nudge_repository_reverify(d.ctx, d.repo_ref, d.namespace, d.name).await;
                }
                d.ctx.metrics.inc_snapshot_deletion_failure(d.namespace);
                report_retry(d.api, d.backup, class.as_deref()).await?;
                tracing::warn!(backup = %d.name, ?class, "batch delete did not settle this member; backing off");
                return Ok(Action::requeue(deletion_requeue(
                    DeletionRequeue::JobFailed,
                )));
            }
            MemberVerdict::Kept(reason) => {
                let rested = at
                    .and_then(|at| now.signed_duration_since(at).to_std().ok())
                    .is_some_and(|age| age >= KEPT_RETRY);
                if !rested {
                    return hold_undeleted(d.ctx, d.api, reason, at, d.kept(d.backup)).await;
                }
            }
        },
        ServerDisposition::NotAMember => {}
    }
    let left: Vec<ServerJobView> = views
        .into_iter()
        .filter(|v| !reaped.contains(&v.job.name))
        .collect();
    enroll(d, state, &left).await
}

/// Fire a wave for this CR, unless its snapshot must be left alone.
async fn enroll(
    d: &ServerDeletion<'_>,
    state: &[Arc<Snapshot>],
    views: &[ServerJobView],
) -> Result<Action> {
    if let Some(reason) = untouchable(d.backup, d.repo, d.server) {
        return hold_undeleted(d.ctx, d.api, reason, None, d.kept(d.backup)).await;
    }
    if let Some(left) = kept_for(d.backup, Utc::now()) {
        return Ok(Action::requeue(left));
    }
    if let Some(refusal) = d.repo.refused {
        let reason = KeepReason::NoConnection(refusal);
        return hold_undeleted(d.ctx, d.api, reason, None, d.kept(d.backup)).await;
    }
    let mut covered = server_covered_uids(views);
    covered.extend(not_to_enroll(state, d.repo));
    fire_batch(
        d.backup,
        d.ctx,
        d.api,
        d.namespace,
        d.name,
        d.job_ns,
        d.repo_ref,
        d.repo,
        state,
        &covered,
    )
    .await
}

/// **Pure.** Why no delete may be tried for `backup` at all, or `None`.
///
/// "No such snapshot" from a server only means something for a snapshot that was taken
/// there. After a repository `nas` on S3 was deleted and created again as a kopia
/// server, the IDs of the old Snapshots do not exist on the server, and the data is
/// still in the bucket.
pub(super) fn untouchable(
    backup: &Snapshot,
    repo: &ResolvedRepository,
    server: &ServerAccess,
) -> Option<KeepReason> {
    let route = RepositoryRoute::Server(server.clone());
    match KopiaWrites::in_repository(&route, repo.mode) {
        KopiaWrites::RefusedHere => Some(KeepReason::ReadOnly),
        KopiaWrites::UpToKopia => {
            (!belongs_to(backup, repo)).then_some(KeepReason::OtherRepository)
        }
    }
}

/// **Pure.** The deleting Snapshots this CR's wave must not take along: those that may be
/// from another repository, those the server just refused or did not show, and those that
/// are settled and only wait for their own reconcile.
pub(super) fn not_to_enroll(state: &[Arc<Snapshot>], repo: &ResolvedRepository) -> HashSet<String> {
    let now = Utc::now();
    state
        .iter()
        .filter(|s| s.metadata.deletion_timestamp.is_some())
        .filter(|s| !belongs_to(s, repo) || recorded_as_deleted(s) || kept_for(s, now).is_some())
        .filter_map(|s| s.uid())
        .collect()
}

/// Release a `Snapshot` whose kopia snapshot is certainly gone.
pub(super) async fn release_deleted(
    ctx: &Context,
    api: &Api<Snapshot>,
    backup: &Snapshot,
    namespace: &str,
) -> Result<Action> {
    io::remove_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
    ctx.metrics
        .inc_snapshot_deletion(namespace, SnapshotDeletionOutcome::Deleted);
    ctx.metrics
        .inc_snapshot_delete_batch_members(BatchMemberOutcome::Deleted, 1);
    tracing::info!(backup = %backup.name_any(), "kopia snapshot is gone from the server; finalizer removed");
    Ok(Action::await_change())
}

/// The repository's batch Jobs with their reports. The Jobs are listed first, so a Job
/// that is seen finished has its last report in the second list.
///
/// A report whose Job is gone (somebody deleted it by hand) counts as a failed Job with
/// that report: it may be the only trace of what was deleted.
async fn server_job_views(d: &ServerDeletion<'_>) -> Result<Vec<ServerJobView>> {
    let job_api: Api<Job> = Api::namespaced(d.ctx.client.clone(), d.job_ns);
    let jobs = list_repo_batch_jobs(&job_api, d.repo_ref).await?;
    let selector = ListParams::default().labels(&batch_job_selector(d.repo_ref));
    let mut reports: BTreeMap<String, ConfigMap> = d
        .reports()
        .list(&selector)
        .await?
        .items
        .into_iter()
        .map(|cm| (cm.name_any(), cm))
        .collect();
    let mut views: Vec<ServerJobView> = jobs
        .into_iter()
        .map(|job| ServerJobView {
            report: reports
                .remove(&job.name)
                .map_or(JobReport::None, |cm| job_report(&cm)),
            job,
        })
        .collect();
    views.extend(reports.values().filter_map(orphaned_report));
    Ok(views)
}

/// **Pure.** What `cm` reports.
pub(super) fn job_report(cm: &ConfigMap) -> JobReport {
    let Some(json) = cm.data.as_ref().and_then(|d| d.get(RESULT_CONFIGMAP_KEY)) else {
        return JobReport::None;
    };
    match serde_json::from_str::<BatchDeleteResult>(json) {
        Ok(result) => JobReport::Members(result),
        Err(e) => {
            tracing::warn!(
                configmap = %cm.name_any(), error = %e,
                "cannot read a batch delete result; keeping every finalizer of that batch"
            );
            JobReport::Unreadable
        }
    }
}

/// The view of a report left behind without its Job, or `None` while it is young.
fn orphaned_report(cm: &ConfigMap) -> Option<ServerJobView> {
    let created = cm.metadata.creation_timestamp.as_ref()?.0.as_second();
    if Utc::now().timestamp() - created < ORPHANED_REPORT_AGE_SECS {
        return None;
    }
    let report = job_report(cm);
    let members = match &report {
        JobReport::Members(result) => {
            let uids = result.members.iter().filter_map(|m| m.uid.clone());
            uids.collect()
        }
        JobReport::None | JobReport::Unreadable => Vec::new(),
    };
    Some(ServerJobView {
        job: BatchJobView {
            name: cm.name_any(),
            members,
            state: BatchJobState::Failed,
            terminal_at: chrono::DateTime::from_timestamp(created, 0),
        },
        report,
    })
}

/// Reap the finished Jobs that may go, after writing down what they say about members
/// that have not seen it yet. A Job whose report could not be written down stays.
/// Returns the names of those that went.
async fn reap_server_jobs(
    d: &ServerDeletion<'_>,
    views: &[ServerJobView],
    state: &[Arc<Snapshot>],
) -> HashSet<String> {
    let mut gone = HashSet::new();
    for reap in server_reap_targets(views, &finalizer_holding_snapshot_uids(state), Utc::now()) {
        let job = reap.target.name.clone();
        let reaped = match record_verdicts(d, &reap, state).await {
            Ok(()) => reap_server_job(d, &reap).await,
            Err(e) => Err(e),
        };
        match reaped {
            Ok(()) => {
                gone.insert(job);
            }
            Err(e) => {
                tracing::warn!(%job, error = %e, "keeping a finished batch delete Job for now");
            }
        }
    }
    gone
}

/// Write each verdict of `reap` on its member, unless it is there already.
async fn record_verdicts(
    d: &ServerDeletion<'_>,
    reap: &ServerReap,
    state: &[Arc<Snapshot>],
) -> Result<()> {
    for snapshot in state {
        let Some(verdict) = snapshot.uid().and_then(|uid| reap.record.get(&uid)) else {
            continue;
        };
        let build = |existing: &[_]| {
            verdict_conditions(existing, verdict, reap.at, d.kept(snapshot))
                .filter(|next| next != existing)
        };
        if build(&existing_conditions(snapshot)).is_none() {
            continue;
        }
        let namespace = snapshot.namespace().unwrap_or_default();
        let api: Api<Snapshot> = Api::namespaced(d.ctx.client.clone(), &namespace);
        io::rewrite_live_conditions(&api, &snapshot.name_any(), build).await?;
    }
    Ok(())
}

/// Delete the report, then the Job, so that a crash in between leaves no report behind.
async fn reap_server_job(d: &ServerDeletion<'_>, reap: &ServerReap) -> Result<()> {
    let name = &reap.target.name;
    io::delete_if_present(&d.reports(), name, &DeleteParams::default()).await?;
    let jobs: Api<Job> = Api::namespaced(d.ctx.client.clone(), d.job_ns);
    io::delete_if_present(&jobs, name, &DeleteParams::background()).await?;
    d.ctx
        .metrics
        .inc_snapshot_delete_batch_job(reap.target.outcome);
    match reap.target.outcome {
        BatchJobOutcome::Failed => d.ctx.metrics.inc_snapshot_delete_batch_members(
            BatchMemberOutcome::Failed,
            reap.target.members as u64,
        ),
        BatchJobOutcome::Succeeded => {}
    }
    Ok(())
}

impl<'a> ServerDeletion<'a> {
    fn reports(&self) -> Api<ConfigMap> {
        Api::namespaced(self.ctx.client.clone(), self.job_ns)
    }

    /// What a message about `backup` names.
    fn kept<'s>(&'s self, backup: &'s Snapshot) -> Kept<'s> {
        Kept {
            login: self.server.login(),
            repository: self.repo_ref,
            backup,
        }
    }
}
