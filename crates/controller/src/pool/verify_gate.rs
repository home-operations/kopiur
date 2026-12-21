//! The verification cap's reconciler-facing step (issue #892): count a
//! repository's live verify Jobs with one selector, then decide, rank and
//! reserve under [`VerifyAdmissionLedger`]'s lock.

use std::num::NonZeroUsize;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::api::ListParams;

use kopiur_api::consts::{MANAGED_BY_LABEL, MANAGED_BY_VALUE, VERIFY_POOL_LABEL};

use super::ledger::{AdmissionGuard, VerifyVerdict};
use super::observe::{ObservedPool, job_key, job_occupies_slot};
use crate::context::Context;
use crate::error::Result;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// What the verify gate decided for one cell.
#[derive(Debug)]
pub enum VerifyAdmission {
    /// `maxConcurrentVerifyJobs: 0`: no cap, so no LIST and no lock.
    Uncapped,
    /// A slot is held. Keep the guard until the Job's apply returns.
    Admitted(AdmissionGuard),
    /// The repository's verify cap is full, or older waiters are ahead.
    Queued {
        /// Effective live verify Jobs against this repository.
        live: usize,
        /// The cap the decision was taken against.
        cap: NonZeroUsize,
        /// Waiters with an older due slot that go first.
        ahead: usize,
    },
}

/// The composed gate: LIST the repository's live verify Jobs, then decide and
/// reserve under the ledger's lock. One function, because a caller that
/// observed, did something else, then decided would reopen the race the ledger
/// closes.
///
/// `cap: None` (`maxConcurrentVerifyJobs: 0`) returns [`VerifyAdmission::Uncapped`]
/// without touching the apiserver or the lock.
///
/// **INVARIANT: the LIST is a quorum read** (no `resourceVersion`), exactly as
/// in [`observe_live_pool`]: a reservation is swept the moment its Job shows
/// up in `seen`, so a stale watch-cache read could undercount and re-admit
/// into the same slot.
///
/// **Scope**: [`Context::watch_scope`](crate::context::Context::watch_scope),
/// like every reconcile-time LIST. One LIST covers the policy namespaces and
/// the operator namespace (Central verifies) alike, because the selector is
/// on the label VALUE, not a namespace. Under a namespaced install a
/// `ClusterRepository`'s cap bounds the verifies in the watched namespace.
pub async fn admit_verify(
    ctx: &Context,
    pool_key: &str,
    job_key: &str,
    due: DateTime<Utc>,
    cap: Option<NonZeroUsize>,
) -> Result<VerifyAdmission> {
    let Some(cap) = cap else {
        return Ok(VerifyAdmission::Uncapped);
    };
    let selector = format!("{VERIFY_POOL_LABEL}={pool_key},{MANAGED_BY_LABEL}={MANAGED_BY_VALUE}");
    let job_api: Api<Job> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let jobs = job_api
        .list(&ListParams::default().labels(&selector))
        .await?
        .items;
    let observed = observe_verify_pool(&jobs, pool_key);
    Ok(
        match ctx.verify_admissions.admit(
            pool_key,
            job_key,
            due,
            &observed,
            cap,
            std::time::Instant::now(),
        ) {
            VerifyVerdict::Admit(guard) => VerifyAdmission::Admitted(guard),
            VerifyVerdict::Queue { live, ahead } => VerifyAdmission::Queued { live, cap, ahead },
        },
    )
}

/// **Pure.** The in-memory half of [`admit_verify`]'s LIST: the live verify
/// Jobs carrying `pool_key` as their [`VERIFY_POOL_LABEL`] value, and the
/// `namespace/name` of every such Job whatever its state.
///
/// A terminal or suspended Job occupies no slot ([`job_occupies_slot`]) but is
/// still `seen`, because its existence is what proves its reservation spent. A
/// Job without the label, or with another repository's value, contributes
/// nothing: the selector already excludes those, and this keeps the rule true
/// for any input. Unlabelled Jobs are what an operator that predates the label
/// minted, so an upgrade can over-admit once and never under-admit.
pub fn observe_verify_pool(jobs: &[Job], pool_key: &str) -> ObservedPool {
    let mut observed = ObservedPool::default();
    for job in jobs {
        let labelled_here = job
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(VERIFY_POOL_LABEL))
            .is_some_and(|v| v == pool_key);
        if !labelled_here {
            continue;
        }
        if let Some(name) = job.metadata.name.as_deref() {
            observed.seen.insert(job_key(
                job.metadata.namespace.as_deref().unwrap_or_default(),
                name,
            ));
        }
        if job_occupies_slot(job) {
            observed.repo_live += 1;
        }
    }
    observed
}
