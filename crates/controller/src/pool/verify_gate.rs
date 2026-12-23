//! The verification cap's reconciler-facing step (issue #892): count a
//! repository's live verify Jobs with one selector, then decide, rank and
//! reserve under [`VerifyAdmissionLedger`]'s lock.

use std::num::NonZeroUsize;

use kopiur_api::consts::VERIFY_POOL_LABEL;

use super::ledger::{VerifyRequest, VerifySlotGuard, VerifyVerdict};
use super::observe::{list_managed_jobs, observe_labelled};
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
    /// A slot is held. Keep the guard until the Job's apply returns, and call
    /// [`VerifySlotGuard::created`] if it succeeded.
    Admitted(VerifySlotGuard),
    /// The repository's verify cap is full, or earlier waiters are ahead.
    Queued {
        /// Effective live verify Jobs against this repository.
        live: usize,
        /// The cap the decision was taken against.
        cap: NonZeroUsize,
        /// Waiters queued earlier that go first.
        ahead: usize,
    },
}

/// The composed gate: LIST the repository's live verify Jobs, then decide and
/// reserve under the ledger's lock. One function, because a caller that
/// observed, did something else, then decided would reopen the race the ledger
/// closes.
///
/// `cap: None` (`maxConcurrentVerifyJobs: 0`) returns [`VerifyAdmission::Uncapped`]
/// without touching the apiserver or any lock. Otherwise it costs ONE
/// label-selected Job LIST per call — per admission attempt, so a queued cell
/// pays one on every 30–60s re-poll.
///
/// The LIST is a quorum read in the watch scope (see `observe::list_managed_jobs`).
/// A quorum read still describes the moment it was SERVED: two cells can both
/// issue it before either creates a Job, and the slower response then arrives
/// after the other cell's create. That is why a created Job keeps its
/// reservation until a LIST shows it ([`VerifySlotGuard::created`]) instead of
/// releasing it on the create — and why the LIST and the decision are one
/// critical section per repository ([`PoolLocks`]): otherwise a third cell's
/// newer LIST could retire that reservation while the slow response is still
/// on its way. Cells of different repositories never wait on each other.
/// It covers the policy namespaces and the operator namespace (Central
/// verifies) alike, because the selector is on the label VALUE, not a
/// namespace. Under a namespaced install a `ClusterRepository`'s cap bounds the
/// verifies in the watched namespace.
pub async fn admit_verify(
    ctx: &Context,
    req: &VerifyRequest<'_>,
    cap: Option<NonZeroUsize>,
) -> Result<VerifyAdmission> {
    let Some(cap) = cap else {
        return Ok(VerifyAdmission::Uncapped);
    };
    // Held across LIST → admit, released on return: before the caller creates
    // the Job.
    let _serialized = ctx.verify_admissions.serialize(req.pool_key).await;
    let jobs = list_managed_jobs(ctx, &format!("{VERIFY_POOL_LABEL}={}", req.pool_key)).await?;
    let observed = observe_labelled(&jobs, VERIFY_POOL_LABEL, req.pool_key);
    let verdict = ctx
        .verify_admissions
        .admit(req, &observed, cap, std::time::Instant::now());
    Ok(match verdict {
        VerifyVerdict::Admit(guard) => VerifyAdmission::Admitted(guard),
        VerifyVerdict::Queue { live, ahead } => VerifyAdmission::Queued { live, cap, ahead },
    })
}
