//! Observing the live pool: which Jobs occupy a slot, and counting a
//! repository's pool with one label selector.

use std::collections::BTreeSet;

use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::api::ListParams;

use kopiur_api::consts::{MANAGED_BY_LABEL, MANAGED_BY_VALUE, REPO_POOL_LABEL};

use super::verdict::PoolCaps;
use crate::context::Context;
use crate::error::Result;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;
#[cfg(doc)]
use crate::naming::repo_label;

/// Whether a pooled `Job` currently OCCUPIES a slot.
///
/// Two exclusions, both load-bearing:
///
/// - **Terminal** ([`crate::snapshot::job_terminal_state`] `is_some`): the work
///   is done, the Job is only waiting out its TTL. Counting it would make a cap
///   of 1 admit one run per TTL window instead of one at a time.
/// - **Suspended**: a Job with `spec.suspend: true` (or a `Suspended=True`
///   condition) has NO pod and is doing no work. Kueue and friends admit Jobs by
///   flipping exactly that field, so counting suspended Jobs would let a queueing
///   system's backlog fill kopiur's pool and deadlock both — kopiur would park
///   new runs behind Jobs that Kueue is holding, forever.
pub fn job_occupies_slot(job: &Job) -> bool {
    if crate::snapshot::job_terminal_state(job).is_some() {
        return false;
    }
    !job_is_suspended(job)
}

/// `spec.suspend: true`, or a `Suspended=True` status condition (what a
/// suspending controller writes once it has torn the pods down).
fn job_is_suspended(job: &Job) -> bool {
    if job.spec.as_ref().and_then(|s| s.suspend) == Some(true) {
        return true;
    }
    job.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|cs| {
            cs.iter()
                .any(|c| c.type_ == "Suspended" && c.status == "True")
        })
}

/// Observe the live pooled mover Jobs behind `repo_pool_value` (a
/// [`repo_label`] value) — the counts plus the identity of every pooled Job the
/// LIST returned (see [`ObservedPool`]).
///
/// **Costs nothing when uncapped.** Both caps `None` returns an empty
/// [`ObservedPool`] without touching the apiserver — the default install must
/// not pay a LIST per reconcile for a feature it does not use. This mirrors the
/// batch-delete dispatcher's cluster-wide LIST, which runs only when
/// `KOPIUR_MAX_CONCURRENT_DELETE_JOBS` is set.
///
/// ONE LIST serves both numbers: an exists-selector on [`REPO_POOL_LABEL`]
/// (plus the managed-by label, so a foreign Job that happens to carry the key
/// cannot inflate the count) returns every pooled Job in the watch scope, and
/// `repo_live` filters that set in memory on the label VALUE. Two selectors
/// would be two round-trips and, worse, two views of a moving cluster — a run
/// could be counted in one and not the other.
///
/// Jobs with no pool label are INVISIBLE here by construction. That is the
/// upgrade-skew contract: Jobs stamped by a kopiur that predates the label are
/// not counted, so an upgrade can briefly over-admit — strictly better than the
/// alternative, where unlabeled Jobs would be counted against every repository
/// at once and park the whole fleet.
///
/// **Scoped to [`Context::watch_scope`](crate::context::Context::watch_scope).**
/// The LIST only sees the namespaces this install watches, so under a
/// NAMESPACED install a `ClusterRepository`'s cap bounds the mover Jobs in the
/// watched namespace, not every namespace using that repository. That is the
/// only answer available — a cluster-wide LIST under a namespaced install's
/// Role RBAC is a permanent 403 that would wedge the reconcile — and it is the
/// same scoping the batch-delete throttle and every other reconcile-time LIST
/// already carries.
///
/// **INVARIANT: this LIST must be a quorum read.** The `ListParams` below must
/// never set `resourceVersion`, `.at("0")`, or a `version_match` — that is not
/// an oversight to "optimize" later. [`AdmissionLedger::admit`]'s
/// reservation-release story depends on it: a created Job's reservation is
/// kept until a LIST shows the Job, and expires after
/// [`CREATED_RESERVATION_TTL`] on the grounds that every LIST issued after the
/// create would have shown it. A watch-cache read can lag behind the apiserver
/// by more than any bound, so it could still miss the Job after the
/// reservation expired, undercount, re-admit into the same slot, and reopen the
/// exact double-admission race the ledger exists to close.
pub async fn observe_live_pool(
    ctx: &Context,
    repo_pool_value: &str,
    caps: PoolCaps,
) -> Result<ObservedPool> {
    if caps.is_uncapped() {
        return Ok(ObservedPool::default());
    }
    let jobs = list_managed_jobs(ctx, REPO_POOL_LABEL).await?;
    Ok(observe_pool(&jobs, repo_pool_value))
}

/// The quorum LIST behind every pool observation: kopiur-managed Jobs in the
/// [`Context::watch_scope`](crate::context::Context::watch_scope) matching
/// `selector` (a label selector such as an exists-selector on
/// [`REPO_POOL_LABEL`], or `verify-pool=<value>`). The managed-by clause is
/// always added, so a foreign Job that happens to carry the key cannot inflate
/// a count.
///
/// **INVARIANT: a quorum read** — no `resourceVersion`, `.at("0")` or
/// `version_match`, for the reason [`observe_live_pool`] spells out: a ledger
/// releases a created Job's reservation once the Job is `seen` or its bounded
/// expiry passes, so an arbitrarily stale read could undercount and re-admit
/// into the same slot.
pub(super) async fn list_managed_jobs(ctx: &Context, selector: &str) -> Result<Vec<Job>> {
    let selector = format!("{selector},{MANAGED_BY_LABEL}={MANAGED_BY_VALUE}");
    let job_api: Api<Job> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    Ok(job_api
        .list(&ListParams::default().labels(&selector))
        .await?
        .items)
}

/// One LIST's worth of pool truth: the two counts [`pool_verdict`] is measured
/// against, plus the identity of every pooled Job the LIST actually returned.
///
/// `seen` is the half [`AdmissionLedger`] needs and the counts cannot supply. A
/// reservation covers the window between "this reconcile decided to create a
/// Job" and "a LIST has shown that Job" (it outlives the create itself, for
/// the LISTs already in flight when the Job appeared); the moment the Job IS
/// visible, the observation already accounts for it and the reservation must
/// not be added on top. `seen` therefore holds EVERY pooled Job returned —
/// terminal and suspended ones included, which the counts deliberately exclude
/// — because a Job's mere existence is what proves its reservation is spent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObservedPool {
    /// Live pooled Jobs against THIS repository.
    pub repo_live: usize,
    /// Live pooled Jobs across every repository in the watch scope.
    pub global_live: usize,
    /// `namespace/name` of every pooled Job the LIST returned, whatever its
    /// state. Sorted (`BTreeSet`) so a `Debug` dump of a failing test is stable.
    pub seen: BTreeSet<String>,
}

/// The `namespace/name` identity a pooled `Job` is reserved and swept under.
///
/// One spelling, shared by [`observe_pool`] and every gate call site: two
/// spellings of "which Job is this" could drift, and a drifted key would make
/// the [`AdmissionLedger`] sweep miss — leaking a reservation until its RAII
/// guard drops or, for a created Job, [`CREATED_RESERVATION_TTL`] passes.
pub fn job_key(namespace: &str, name: &str) -> String {
    format!("{namespace}/{name}")
}

/// The in-memory half of [`observe_live_pool`], split out so the filtering rules
/// are unit-testable without a cluster. [`observe_labelled`] over
/// [`REPO_POOL_LABEL`].
pub fn observe_pool(jobs: &[Job], repo_pool_value: &str) -> ObservedPool {
    observe_labelled(jobs, REPO_POOL_LABEL, repo_pool_value)
}

/// One LIST's [`ObservedPool`] for the pool `label`: every Job carrying the
/// label is `seen` and, if it occupies a slot ([`job_occupies_slot`]), counts
/// toward `global_live`; those whose value is `value` count toward
/// `repo_live` too. Shared by the mover pool ([`REPO_POOL_LABEL`]) and the
/// verify cap (`VERIFY_POOL_LABEL`).
///
/// A Job without the label contributes to NEITHER count and is not `seen`.
/// The LIST's selector already excludes those, so this is belt-and-braces —
/// but it is the belt that keeps the upgrade-skew contract (a Job minted
/// before the label existed is never counted) true for any input.
pub fn observe_labelled(jobs: &[Job], label: &str, value: &str) -> ObservedPool {
    let mut observed = ObservedPool::default();
    for job in jobs {
        let Some(job_value) = job.metadata.labels.as_ref().and_then(|l| l.get(label)) else {
            continue;
        };
        if let Some(name) = job.metadata.name.as_deref() {
            observed.seen.insert(job_key(
                job.metadata.namespace.as_deref().unwrap_or_default(),
                name,
            ));
        }
        if job_occupies_slot(job) {
            observed.global_live += 1;
            observed.repo_live += usize::from(job_value == value);
        }
    }
    observed
}

/// The counts alone, for the call sites and tests that do not need `seen`.
pub fn count_pool(jobs: &[Job], repo_pool_value: &str) -> (usize, usize) {
    let observed = observe_pool(jobs, repo_pool_value);
    (observed.repo_live, observed.global_live)
}
