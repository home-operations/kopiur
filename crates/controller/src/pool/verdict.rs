//! The admission gate's pure decision: [`pool_verdict`] over the caps and the
//! observed pool, no IO.

use std::num::NonZeroUsize;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

// --- the admission gate ------------------------------------------------------

/// What KIND of pooled run is asking to launch, from the gate's point of view.
///
/// Narrower than [`MoverJobKind`] on purpose: membership (which flavors OCCUPY a
/// slot) and admission (which flavors may be HELD from taking one) are different
/// questions with different answers, and collapsing them cost us the restore
/// guarantee once already. Every variant here is in the pool by
/// [`counts_toward_repo_pool`] — a flavor that is out of the pool never reaches
/// this gate at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PoolClass {
    /// A `Snapshot` backup run. Parkable.
    Backup,
    /// A `RepositoryReplication`/`SnapshotReplication` run reading the source
    /// repository. Parkable.
    Replication,
    /// A `Restore` run. **Never parked** — see [`pool_verdict`] — but it still
    /// RESERVES: never-held is not the same as never-counted, and the restore
    /// path takes its slot through [`reserve_slot`], which has no park outcome
    /// to dispose of.
    Restore,
}

/// The two caps a pooled run is measured against: the repository's own
/// `spec.concurrency.maxConcurrentJobs` and the cluster-operator's
/// `KOPIUR_MAX_CONCURRENT_JOBS` backstop.
///
/// Both are `Option<NonZeroUsize>` because "uncapped" and "cap of zero" must not
/// be confusable at a call site: a `Some(0)` here would mean "admit nothing",
/// i.e. a repository that never runs another Job. `None` on BOTH is the default
/// install, and [`observe_live_pool`] short-circuits it without a LIST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PoolCaps {
    /// The per-repository cap (`spec.concurrency.maxConcurrentJobs`), the
    /// primary knob.
    pub repo: Option<NonZeroUsize>,
    /// The cluster-wide backstop (`KOPIUR_MAX_CONCURRENT_JOBS`), counted across
    /// EVERY repository.
    pub global: Option<NonZeroUsize>,
}

impl PoolCaps {
    /// Whether any cap is set at all. `false` ⇒ nothing to count, so the gate
    /// costs exactly one branch and no API call.
    pub fn is_uncapped(self) -> bool {
        self.repo.is_none() && self.global.is_none()
    }
}

/// The gate's answer for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolVerdict {
    /// Mint the mover Job now.
    Admit,
    /// Hold the run: no Job, no staging, no side effects. Carries the counts
    /// that produced the decision so the park message can name them.
    Park {
        /// Live pooled Jobs against THIS repository.
        repo_live: usize,
        /// Live pooled Jobs across every repository.
        global_live: usize,
    },
}

/// Decide whether a pooled run may launch. **Pure** — the counting is
/// [`observe_live_pool`]'s job — so the whole truth table is a unit test.
///
/// [`PoolClass::Restore`] is `Admit` unconditionally, at or over either cap. A
/// restore is a recovery in progress; queueing one behind routine backups is
/// exactly backwards. It still COUNTS — its Job carries the pool label, AND it
/// takes a ledger reservation from the instant it is admitted
/// ([`AdmissionLedger::reserve`]) — so a restore displaces backups rather than
/// adding to them, from the decision onward rather than only once its Job is
/// visible to a LIST. That is the behavior a cap is actually asked for.
///
/// For the parkable classes a cap that is SET and already met holds the run.
/// The two caps are independent and either alone is sufficient to park: the
/// per-repository cap protects one backend, the global backstop protects the
/// cluster, and a run must satisfy both.
///
/// Exhaustive over [`PoolClass`]: a new pooled work kind cannot compile until
/// its parkability is decided here.
pub fn pool_verdict(
    class: PoolClass,
    repo_live: usize,
    global_live: usize,
    caps: PoolCaps,
) -> PoolVerdict {
    match class {
        PoolClass::Restore => PoolVerdict::Admit,
        PoolClass::Backup | PoolClass::Replication => {
            let at_repo_cap = caps.repo.is_some_and(|c| repo_live >= c.get());
            let at_global_cap = caps.global.is_some_and(|c| global_live >= c.get());
            if at_repo_cap || at_global_cap {
                PoolVerdict::Park {
                    repo_live,
                    global_live,
                }
            } else {
                PoolVerdict::Admit
            }
        }
    }
}
