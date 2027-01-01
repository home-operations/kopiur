//! Reading the repository's batch-deletion Jobs: membership, terminal views,
//! reaping, and the terminating-namespace resolution the fire path consumes.

use std::borrow::Borrow;
use std::collections::HashSet;

use k8s_openapi::api::batch::v1::Job;
use kube::api::{DeleteParams, ListParams};
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryRef;

use crate::metrics::{BatchJobOutcome, BatchMemberOutcome};

use crate::consts::{
    DELETE_MEMBERS_ANNOTATION, DELETE_REPO_LABEL, MANAGED_BY_LABEL, MANAGED_BY_VALUE, OP_LABEL,
    OP_SNAPSHOT_DELETE_BATCH, SNAPSHOT_CLEANUP_FINALIZER,
};
use crate::context::Context;
use crate::error::Result;
use crate::io;

use super::{
    BatchJobState, BatchJobView, FAILED_BATCH_REAP_AGE, job_terminal_state, reap_targets,
    repo_label,
};

/// LIST this repository's batch delete Jobs in the placement namespace (label
/// selector: managed-by + the batch op + the repo hash) and reduce each to a pure
/// [`BatchJobView`] the classifiers operate on.
pub(super) async fn list_repo_batch_jobs(
    job_api: &Api<Job>,
    repo_ref: &RepositoryRef,
) -> Result<Vec<BatchJobView>> {
    let jobs = job_api
        .list(&ListParams::default().labels(&batch_job_selector(repo_ref)))
        .await?
        .items;
    Ok(jobs.iter().filter_map(batch_job_view).collect())
}

/// Selects one repository's batch delete Jobs, and the results that carry the same
/// labels.
pub(super) fn batch_job_selector(repo_ref: &RepositoryRef) -> String {
    format!(
        "{MANAGED_BY_LABEL}={MANAGED_BY_VALUE},{OP_LABEL}={OP_SNAPSHOT_DELETE_BATCH},{DELETE_REPO_LABEL}={}",
        repo_label(repo_ref)
    )
}

/// The member `Snapshot` UIDs a batch Job covers, parsed from its
/// [`DELETE_MEMBERS_ANNOTATION`] (comma-joined). Empty ⇒ not a batch Job / no
/// members. Shared with [`crate::sweep`]'s leak backstop.
pub(crate) fn batch_job_members(job: &Job) -> Vec<String> {
    job.annotations()
        .get(DELETE_MEMBERS_ANNOTATION)
        .map(|v| {
            v.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Reduce a batch delete `Job` to the pure [`BatchJobView`] the classifiers use.
/// `None` when the Job carries no member annotation (not one of ours / malformed).
pub(super) fn batch_job_view(job: &Job) -> Option<BatchJobView> {
    let members = batch_job_members(job);
    if members.is_empty() {
        return None;
    }
    let state = match job_terminal_state(job) {
        None => BatchJobState::Live,
        Some(true) => BatchJobState::Succeeded,
        Some(false) => BatchJobState::Failed,
    };
    Some(BatchJobView {
        name: job.name_any(),
        members,
        state,
        terminal_at: job_terminal_at(job),
    })
}

/// When a Job went terminal: its `completionTime` (success) else the `Failed`
/// condition's transition time. `None` while running (or a status missing both) —
/// [`reap_targets`] treats that as not-yet-old-enough.
pub(crate) fn job_terminal_at(job: &Job) -> Option<chrono::DateTime<chrono::Utc>> {
    let status = job.status.as_ref()?;
    if let Some(ct) = status.completion_time.as_ref() {
        return chrono::DateTime::from_timestamp(ct.0.as_second(), 0);
    }
    status
        .conditions
        .as_ref()?
        .iter()
        .find(|c| c.type_ == "Failed" && c.status == "True")
        .and_then(|c| c.last_transition_time.as_ref())
        .and_then(|t| chrono::DateTime::from_timestamp(t.0.as_second(), 0))
}

/// The UIDs of `Snapshot`s still holding the cleanup finalizer — the "delete
/// still pending" set that spares a batch Job from reaping. The ONE home for both
/// readers:
///
/// - the dispatcher ([`reap_batch_jobs`]) passes its reflector store's rows
///   (`Arc<Snapshot>`), gating a SUCCEEDED batch Job's reap;
/// - the GC sweep (`sweep::pass`) passes its OWN complete LIST (`Snapshot`).
///   That read is always trustworthy (unlike a possibly-cold store), and a
///   failed list aborts the whole pass upstream, never reaping on an empty read.
pub(crate) fn finalizer_holding_snapshot_uids<S: Borrow<Snapshot>>(
    snapshots: &[S],
) -> HashSet<String> {
    snapshots
        .iter()
        .map(Borrow::borrow)
        .filter(|s| {
            s.finalizers()
                .iter()
                .any(|f| f == SNAPSHOT_CLEANUP_FINALIZER)
        })
        .filter_map(|s| s.uid())
        .collect()
}

/// Delete the terminal batch Jobs eligible for reaping (pure [`reap_targets`]),
/// bumping the whole-Job outcome metric at this single point. Best-effort per Job:
/// a 404 (already reaped by a sibling reconcile) is silent, any other error logs
/// and is retried next pass. Batch Jobs carry NO `ttlSecondsAfterFinished`, so a
/// member reconcile can always observe the terminal Job before it is reaped here.
pub(super) async fn reap_batch_jobs(
    job_api: &Api<Job>,
    ctx: &Context,
    views: &[BatchJobView],
    holding: &HashSet<String>,
) {
    for target in reap_targets(views, holding, chrono::Utc::now(), FAILED_BATCH_REAP_AGE) {
        match job_api
            .delete(&target.name, &DeleteParams::background())
            .await
        {
            Ok(_) => {
                ctx.metrics.inc_snapshot_delete_batch_job(target.outcome);
                // The FAILED per-member metric is emitted ONCE here (its members
                // never drain their own finalizers, so they have no per-member
                // site). A SUCCEEDED Job's members each emit `deleted` as they
                // drain (`dispatch_batch_for_member`), so nothing is counted here
                // for it. Exhaustive over the outcome so a new one must decide.
                match target.outcome {
                    BatchJobOutcome::Failed => ctx.metrics.inc_snapshot_delete_batch_members(
                        BatchMemberOutcome::Failed,
                        target.members as u64,
                    ),
                    BatchJobOutcome::Succeeded => {}
                }
            }
            Err(kube::Error::Api(e)) if e.code == 404 => {}
            Err(e) => {
                tracing::warn!(job = %target.name, error = %e, "batch delete Job reap failed (skipped)")
            }
        }
    }
}

/// Resolving pending-delete candidate namespaces' terminating state, split by
/// READ CONFIDENCE so the plan/count path and the FIRE path treat an UNREADABLE
/// namespace differently — they must (see the field docs).
pub(super) struct TerminatingNamespaces {
    /// Namespaces a successful GET proved TERMINATING (`Ok(true)`). ONLY these
    /// feed plan evaluation ([`batch::pending_members`]) and breaker
    /// counting-as-terminating: an unreadable namespace must NOT flip a
    /// retain-destined draining child into a destructive `DeleteSnapshot` member
    /// in a namespace that is NOT being deleted. This keeps the peer-driven batch
    /// path symmetric with the finalizer's self-CR path, which resolves the same
    /// read to NOT-terminating (`unwrap_or(false)`).
    pub(super) confirmed: HashSet<String>,
    /// Namespaces whose terminating-ness could NOT be read (`Err`). EXCLUDED from
    /// plan evaluation / counting-as-terminating (a retain-cascade child keeps
    /// retain semantics), but folded into the FIRE path's ns-Orphan exclusion (via
    /// [`Self::orphan_exclusion`]) AND excluded from the FIRE set OUTRIGHT: a peer
    /// whose namespace we cannot confirm terminating is never deleted on the
    /// assumption that it is — its own self-fire (authoritative LIVE resolution)
    /// drains it. Counting such a member toward the breaker is still fine
    /// (over-count is fail-safe).
    pub(super) unreadable: HashSet<String>,
}

impl TerminatingNamespaces {
    /// `confirmed ∪ unreadable` — the set fed to the FIRE path's ns-Orphan
    /// exclusion ([`batch::FireEligibility::terminating_namespaces`]): an
    /// `onNamespaceDelete: Orphan` peer whose namespace is terminating OR unreadable
    /// plans `OrphanSnapshot` on its OWN reconcile and must never be deleted by a
    /// peer's fire.
    pub(super) fn orphan_exclusion(&self) -> HashSet<String> {
        self.confirmed.union(&self.unreadable).cloned().collect()
    }
}

/// Resolve, once per DISTINCT namespace, whether it is TERMINATING (the same
/// `namespace_is_terminating` check the finalizer path uses for the self CR),
/// splitting the result into CONFIRMED-terminating (`Ok(true)`) and UNREADABLE
/// (`Err`) sets. `namespaces` are the pending-delete CANDIDATE namespaces
/// ([`batch::pending_candidate_namespaces`]), resolved BEFORE the counting set is
/// built so each member's plan is evaluated in its real `(ns_terminating,
/// ns_policy)` form. Bounded — a candidate must carry a `deletionTimestamp`, so
/// this is the set of CRs actually being deleted for the repo, not the whole store.
///
/// The Err direction is NOT treated as terminating for plan/count (that would let
/// a transient read error flip a retain-destined child into a destructive external
/// delete under `onNamespaceDelete: Delete` — deleting data Retain promised to keep
/// in a namespace that is NOT being deleted). Instead, an unreadable namespace is
/// (a) excluded from plan/count-as-terminating — matching the self-CR path's
/// `unwrap_or(false)` — while still (b) protecting its `Orphan` peers on the fire
/// path (via [`TerminatingNamespaces::orphan_exclusion`]) and (c) withheld from the
/// FIRE set outright. (A 403 in a namespaced-scope install resolves to `Ok(false)`
/// — "not terminating" — inside `namespace_is_terminating`, so it lands in NEITHER
/// set and never wedges an install that legitimately cannot read Namespaces.)
pub(super) async fn resolve_terminating_namespaces(
    ctx: &Context,
    namespaces: &std::collections::BTreeSet<String>,
) -> TerminatingNamespaces {
    let mut confirmed = HashSet::new();
    let mut unreadable = HashSet::new();
    for ns in namespaces {
        match io::namespace_is_terminating(&ctx.client, ns).await {
            Ok(true) => {
                confirmed.insert(ns.clone());
            }
            Ok(false) => {}
            Err(_) => {
                unreadable.insert(ns.clone());
            }
        }
    }
    TerminatingNamespaces {
        confirmed,
        unreadable,
    }
}

/// **Pure.** The [`crate::pool::job_key`] of every batch Job in `views` that
/// has FINISHED (succeeded or failed) — what the delete ledger may release a
/// created reservation for, because the Job no longer occupies a slot.
///
/// Exhaustive over [`BatchJobState`]: a new state cannot compile until it is
/// decided here whether its Job still holds its repository's delete slot.
pub(super) fn finished_batch_job_keys(
    job_ns: &str,
    views: &[BatchJobView],
) -> std::collections::BTreeSet<String> {
    views
        .iter()
        .filter(|v| match v.state {
            BatchJobState::Live => false,
            BatchJobState::Succeeded | BatchJobState::Failed => true,
        })
        .map(|v| crate::pool::job_key(job_ns, &v.name))
        .collect()
}
