//! Per-repository mover-Job **pool membership**: which flavors of mover Job
//! count toward a repository's `spec.concurrency.maxConcurrentJobs`, and the
//! label that makes the pool countable with one selector.
//!
//! Membership is a policy decision, so it lives in exactly ONE place: the
//! exhaustive `match` in [`counts_toward_repo_pool`]. Every mover-spawning path
//! names its [`MoverJobKind`] there, so "does a pin Job compete with backups?"
//! has a single answer that a test can read off, rather than N label blocks
//! that can silently disagree. A new mover flavor cannot be added to
//! [`MoverJobKind`] without deciding — the `match` has no `_ =>` arm.
//!
//! The label itself is [`kopiur_api::consts::REPO_POOL_LABEL`], stamped through
//! `inputs.labels` so `build_job` mirrors it onto both the `Job` and its pod
//! template.
//!
//! The second half of this module is the **admission gate** the label makes
//! possible: [`observe_live_pool`] counts the pool with ONE selector,
//! [`pool_verdict`] — pure, exhaustive, no IO — decides whether a run may mint
//! its mover Job now or must park, and [`AdmissionLedger`] makes the
//! observe→decide→create sequence atomic so two simultaneous reconciles cannot
//! both read an empty pool. The pieces are deliberately split so every
//! interesting case is a table-driven unit test rather than a cluster fixture.
//!
//! **Every admitted run reserves, restores included.** "Never parked" and "never
//! counted" are different claims, and conflating them cost the cap its
//! guarantee once: a restore that took no reservation was invisible between its
//! own admission and its Job's appearance in the LIST, so a backup reconciling
//! in that window saw spare capacity and launched beside it. A restore now holds
//! a reservation from the instant it is admitted ([`reserve_slot`]) — it is
//! still admitted at and over every cap, it simply DISPLACES the routine work it
//! was always documented to displace, from the decision rather than from the
//! Job.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use k8s_openapi::api::batch::v1::Job;
use kube::Api;
use kube::api::ListParams;

use kopiur_api::common::RepositoryRef;
use kopiur_api::consts::{MANAGED_BY_LABEL, MANAGED_BY_VALUE, REPO_POOL_LABEL};

use crate::context::Context;
use crate::error::Result;
use crate::naming::repo_label;

/// Every flavor of mover `Job` kopiur spawns, as the pool-membership decision
/// sees them. One variant per job-build path.
///
/// Deliberately its own enum rather than a reuse of `OP_*` label constants: the
/// question here is "does this run compete for a repository's concurrency
/// budget", which is not the same partition as the op string the mover
/// dispatches on (a restore's direct and populator Jobs are one kind here; a
/// bootstrap and a catalog re-scan are one kind here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoverJobKind {
    /// `Snapshot` backup mover (`crate::snapshot`).
    Backup,
    /// `Restore` mover — both the direct and the populator Job, which share one
    /// build path (`crate::restore::run_restore_mover`).
    Restore,
    /// `RepositoryReplication` `kopia repository sync-to` mirror.
    RepositoryReplication,
    /// `SnapshotReplication` `kopia snapshot migrate` copy.
    SnapshotReplication,
    /// `Maintenance` quick/full run.
    Maintenance,
    /// `SnapshotPolicy` verification (quick or deep).
    Verification,
    /// `Snapshot` pin/unpin.
    Pin,
    /// Batched `snapdel-*` snapshot-delete Job.
    SnapshotDeleteBatch,
    /// Repository bootstrap / catalog re-scan (`<repo>-discovery`), for both
    /// repository kinds.
    Discovery,
    /// The CLI's read-only `kopiur browse` session pod.
    BrowseSession,
}

/// Does this flavor of mover Job count toward its repository's
/// `spec.concurrency.maxConcurrentJobs`?
///
/// **The whole decision table.** `true` for the flavors that do the bulk data
/// work a user throttles a backend against: backups, restores, and the SOURCE
/// side of either replication.
///
/// `false` for everything else, and each `false` is deliberate:
///
/// - **Maintenance** is the *cure* for an overloaded repository (it compacts
///   indexes and drops unreferenced blobs). Queuing it behind a saturated
///   backup pool would make a struggling repository permanently unmaintainable.
/// - **Verification** and **Pin** are cheap metadata operations; a pin is a
///   single manifest rewrite, and both are operator/housekeeping-driven rather
///   than user-scheduled load.
/// - **SnapshotDeleteBatch** has its own per-repository cap
///   (`spec.concurrency.maxConcurrentDeleteJobs`, default 1, enforced by
///   [`DeleteAdmissionLedger`]), and it *reduces* repository load; holding a
///   delete behind backups grows the backlog it exists to drain.
/// - **Discovery** (bootstrap / catalog re-scan) is what makes a repository
///   `Ready` in the first place. Gating it on a pool that only fills once the
///   repository IS ready would deadlock a fresh repository.
/// - **BrowseSession** is an interactive `kubectl kopiur browse` pod a human is
///   waiting on; parking it behind a nightly backup queue would read as a hung
///   command.
///
/// Exhaustive: a new [`MoverJobKind`] cannot compile until it is classified.
pub fn counts_toward_repo_pool(kind: MoverJobKind) -> bool {
    match kind {
        MoverJobKind::Backup
        | MoverJobKind::Restore
        | MoverJobKind::RepositoryReplication
        | MoverJobKind::SnapshotReplication => true,
        MoverJobKind::Maintenance
        | MoverJobKind::Verification
        | MoverJobKind::Pin
        | MoverJobKind::SnapshotDeleteBatch
        | MoverJobKind::Discovery
        | MoverJobKind::BrowseSession => false,
    }
}

/// The `(key, value)` [`REPO_POOL_LABEL`] entry for a run of `kind` against
/// `repo_ref` — or `None` when the flavor is excluded from the pool, so
/// `labels.extend(repo_pool_label(..))` leaves an excluded Job's metadata
/// byte-identical to what it carried before pooling existed.
///
/// **`repo_ref` must be NORMALIZED** — the ref a
/// `crate::io::ResolvedRepository::repository_ref` (equivalently
/// `kopiur_api::common::normalized_repository_ref`) produced, never a raw spec
/// ref. [`repo_label`] hashes `repository:{ns}/{name}`, so a `Repository` ref
/// carrying `namespace: None` hashes `repository:/{name}` and lands the run in
/// a pool of its own — splitting one repository's cap in two, silently. Every
/// caller therefore passes the ref it actually RESOLVED against.
pub fn repo_pool_label(kind: MoverJobKind, repo_ref: &RepositoryRef) -> Option<(String, String)> {
    counts_toward_repo_pool(kind).then(|| (REPO_POOL_LABEL.to_string(), repo_label(repo_ref)))
}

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
/// reservation-release story depends on this call seeing a just-created Job
/// the instant it exists: a watch-cache read can lag behind the apiserver, so
/// it could miss a Job whose reservation was already dropped (because minting
/// that Job was itself the release). The next reconcile's LIST would then
/// undercount, re-admit into the same slot, and reopen the exact double-
/// admission race the ledger exists to close.
pub async fn observe_live_pool(
    ctx: &Context,
    repo_pool_value: &str,
    caps: PoolCaps,
) -> Result<ObservedPool> {
    if caps.is_uncapped() {
        return Ok(ObservedPool::default());
    }
    let selector = format!("{REPO_POOL_LABEL},{MANAGED_BY_LABEL}={MANAGED_BY_VALUE}");
    let job_api: Api<Job> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let jobs = job_api
        .list(&ListParams::default().labels(&selector))
        .await?
        .items;
    Ok(observe_pool(&jobs, repo_pool_value))
}

/// One LIST's worth of pool truth: the two counts [`pool_verdict`] is measured
/// against, plus the identity of every pooled Job the LIST actually returned.
///
/// `seen` is the half [`AdmissionLedger`] needs and the counts cannot supply. A
/// reservation exists only to cover the window between "this reconcile decided
/// to create a Job" and "that Job is visible to a LIST"; the moment the Job IS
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
/// guard drops.
pub fn job_key(namespace: &str, name: &str) -> String {
    format!("{namespace}/{name}")
}

/// The in-memory half of [`observe_live_pool`], split out so the filtering rules
/// are unit-testable without a cluster.
///
/// A Job with no [`REPO_POOL_LABEL`] contributes to NEITHER count and is not
/// `seen`. The LIST's exists-selector already excludes those, so this is
/// belt-and-braces — but it is the belt that keeps the upgrade-skew contract
/// true if this ever grows a store-backed caller whose input is not
/// pre-filtered.
pub fn observe_pool(jobs: &[Job], repo_pool_value: &str) -> ObservedPool {
    let mut observed = ObservedPool::default();
    for job in jobs {
        let Some(value) = job
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(REPO_POOL_LABEL))
        else {
            continue;
        };
        if let Some(name) = job.metadata.name.as_deref() {
            observed.seen.insert(job_key(
                job.metadata.namespace.as_deref().unwrap_or_default(),
                name,
            ));
        }
        if !job_occupies_slot(job) {
            continue;
        }
        observed.global_live += 1;
        if value == repo_pool_value {
            observed.repo_live += 1;
        }
    }
    observed
}

/// The counts alone, for the call sites and tests that do not need `seen`.
pub fn count_pool(jobs: &[Job], repo_pool_value: &str) -> (usize, usize) {
    let observed = observe_pool(jobs, repo_pool_value);
    (observed.repo_live, observed.global_live)
}

// --- the admission ledger: making observe→decide→create atomic ---------------

/// Reservations, `pool key → the {namespace}/{name} of each Job promised but not
/// yet observed`. A [`BTreeMap`]/[`BTreeSet`] rather than a hash map because the
/// contents are tiny (one entry per in-flight admission) and a stable ordering
/// makes a `Debug` dump of a failing test readable.
type Reservations = BTreeMap<String, BTreeSet<String>>;

/// Take the ledger lock, recovering from a poisoned mutex.
///
/// A poisoned lock here means some reconcile panicked while holding it. The
/// guarded value is a plain set of strings with no broken invariant to inherit,
/// and refusing to admit anything ever again would be a far worse failure than
/// carrying on, so the poison is deliberately absorbed.
fn lock_reservations(inner: &Mutex<Reservations>) -> std::sync::MutexGuard<'_, Reservations> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The in-process record of admissions this leader has GRANTED but whose Jobs a
/// LIST cannot see yet.
///
/// **Why this exists.** [`observe_live_pool`] and the Job `apply` that follows
/// it are separated by the whole launch path — mover-identity resolution,
/// credential projection, source staging — many API round-trips wide. Two
/// `Snapshot`s created a millisecond apart are reconciled concurrently
/// (`KOPIUR_RECONCILE_CONCURRENCY`, default 8); both LIST an empty pool, both
/// see `0 < 1`, both `Admit`, and a `maxConcurrentJobs: 1` repository runs two
/// movers. The LIST is a read of the past; the ledger is the record of the
/// decisions that have already been made against it. Decide and reserve happen
/// under ONE lock ([`AdmissionLedger::admit`]) — that atomicity is the fix.
///
/// **Why in-process state is sound.** Only the LEADER reconciles (leader
/// election), so there is never a second replica whose ledger this would have to
/// agree with. On failover the new leader starts EMPTY, which reopens exactly
/// the pre-fix window for the length of one reconcile pass — a bounded,
/// once-per-failover overshoot rather than a steady-state one. The observed LIST
/// remains the source of truth; the ledger only ever ADDS to it, so a lost
/// ledger can over-admit but never under-admit (it cannot park a repository that
/// has room).
///
/// **Why it cannot leak.** A granted reservation is handed back as an
/// [`AdmissionGuard`] whose `Drop` releases it, so every exit from the launch
/// path — Job applied, apply failed, mid-path error, early return — releases it
/// exactly once, including on an unwinding panic. On top of that, every pass
/// through [`admit`](Self::admit) sweeps any reservation whose Job the LIST can
/// now SEE: observed truth supersedes a promise, so even a reservation somehow
/// held past its Job's creation cannot park a repository forever.
///
/// Cheap to clone (one `Arc`), and never touched at all on the uncapped default
/// path — [`admit_or_park`] checks [`PoolCaps::is_uncapped`] before the lock.
#[derive(Debug, Clone, Default)]
pub struct AdmissionLedger {
    inner: Arc<Mutex<Reservations>>,
}

/// The [`AdmissionLedger`]'s answer for one run: [`pool_verdict`]'s decision
/// taken against `observed + reservations`, with the reservation attached.
#[derive(Debug)]
pub enum LedgerVerdict {
    /// Mint the mover Job now. `reservation` is `Some` whenever the ledger was
    /// consulted at all — EVERY admitted class occupies its slot from the
    /// instant it is promised, and the guard MUST be held until the Job exists.
    /// `None` only when the gate short-circuited before the ledger: the
    /// uncapped default ([`PoolCaps::is_uncapped`]), where there is no budget
    /// to protect, and the callers' own "the gate did not run" cases.
    Admit {
        /// The held reservation — drop it once the Job is applied (or the
        /// attempt failed).
        reservation: Option<AdmissionGuard>,
    },
    /// Hold the run. Carries the EFFECTIVE counts (observed plus outstanding
    /// reservations) that produced the decision, so the park message names the
    /// numbers the gate actually judged against.
    Park {
        /// Effective live pooled Jobs against THIS repository.
        repo_live: usize,
        /// Effective live pooled Jobs across every repository.
        global_live: usize,
    },
}

/// A held pool reservation. Releases it on `Drop`.
///
/// RAII rather than an explicit release call because the launch path has many
/// exits (a `?` on any of a dozen awaits, an early `return` on a missing
/// dependency, a panic) and each one must release. A forgotten release would
/// park the repository until the operator restarted.
#[derive(Debug)]
#[must_use = "the reservation is released when this guard drops; bind it for the \
              whole window between the admission and the Job's creation"]
pub struct AdmissionGuard {
    inner: Arc<Mutex<Reservations>>,
    pool_key: String,
    job_key: String,
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut held = lock_reservations(&self.inner);
        if let Some(pool) = held.get_mut(&self.pool_key) {
            pool.remove(&self.job_key);
            // Prune the empty set so an install with many repositories does not
            // accumulate one map entry per pool key it has ever admitted from.
            if pool.is_empty() {
                held.remove(&self.pool_key);
            }
        }
    }
}

impl AdmissionLedger {
    /// Decide and reserve **atomically**: sweep spent reservations, add the
    /// outstanding ones to `observed`, run [`pool_verdict`] over the sum, and —
    /// on `Admit` — record this run's reservation, all under one lock.
    ///
    /// `pool_key` is the [`repo_label`] value; `job_key` is [`job_key`] over the
    /// namespace and name of the Job this run is about to create. The Job key is
    /// the reservation's identity precisely because it is what the sweep can
    /// match against [`ObservedPool::seen`] — and it makes a repeated reserve for
    /// one run idempotent, since re-inserting the same key into the set is a
    /// no-op.
    ///
    /// Exhaustive over [`PoolClass`]: a new pooled work kind cannot compile
    /// until its reservation behavior is decided here.
    pub fn admit(
        &self,
        pool_key: &str,
        job_key: &str,
        observed: &ObservedPool,
        class: PoolClass,
        caps: PoolCaps,
    ) -> LedgerVerdict {
        let mut held = lock_reservations(&self.inner);
        sweep_observed(&mut held, &observed.seen);
        let repo_reserved = held.get(pool_key).map_or(0, BTreeSet::len);
        let global_reserved: usize = held.values().map(BTreeSet::len).sum();
        let repo_live = observed.repo_live + repo_reserved;
        let global_live = observed.global_live + global_reserved;
        match pool_verdict(class, repo_live, global_live, caps) {
            PoolVerdict::Park {
                repo_live,
                global_live,
            } => LedgerVerdict::Park {
                repo_live,
                global_live,
            },
            PoolVerdict::Admit => {
                let reservation = match class {
                    // EVERY admitted class reserves, including the never-parked
                    // one. A restore has no decision of its OWN to protect —
                    // it is admitted at and over every cap — but its slot is
                    // taken from this instant, and a concurrently reconciling
                    // backup that LISTed the pool before the restore's Job
                    // existed would otherwise see spare capacity and launch
                    // beside it. The double-charge that once justified skipping
                    // this cannot happen: `sweep_observed` drops the
                    // reservation the moment the LIST can see the Job.
                    PoolClass::Backup | PoolClass::Replication | PoolClass::Restore => {
                        insert_reservation(&mut held, &self.inner, pool_key, job_key)
                    }
                };
                LedgerVerdict::Admit {
                    reservation: Some(reservation),
                }
            }
        }
    }

    /// Reserve a slot with **no verdict at all** — the unconditional admission
    /// [`PoolClass::Restore`] gets.
    ///
    /// Deliberately a separate entry point rather than a `Restore` call into
    /// [`admit`](Self::admit): a restore has no park outcome, and giving its
    /// call site a [`LedgerVerdict`] would hand it a `Park` variant it must
    /// then dispose of at RUNTIME — an `unreachable!()`, or worse a silent
    /// `_ =>`. Returning the guard directly makes "a restore was parked"
    /// unrepresentable in the type the restore path actually holds, which is
    /// the property this repo trades Go for.
    ///
    /// Sweeps spent reservations first, exactly as [`admit`](Self::admit) does,
    /// so an unconditional admission cannot let a stale promise accumulate.
    pub fn reserve(
        &self,
        pool_key: &str,
        job_key: &str,
        observed: &ObservedPool,
    ) -> AdmissionGuard {
        let mut held = lock_reservations(&self.inner);
        sweep_observed(&mut held, &observed.seen);
        insert_reservation(&mut held, &self.inner, pool_key, job_key)
    }

    /// Outstanding reservations, `pool key → job keys`. Test-only: production
    /// code must read the ledger through [`admit`](Self::admit) or
    /// [`reserve`](Self::reserve), the only places the decide-and-reserve pair
    /// is atomic.
    #[cfg(test)]
    fn outstanding(&self) -> Reservations {
        self.outstanding_for_test()
    }

    /// [`outstanding`](Self::outstanding) for the reconcilers' own gate tests,
    /// which live in other modules. Same test-only contract.
    #[cfg(test)]
    pub(crate) fn outstanding_for_test(&self) -> Reservations {
        lock_reservations(&self.inner).clone()
    }
}

/// The caps a snapshot-delete batch is admitted against (issue #477).
///
/// Unlike [`PoolCaps`], the per-repository cap is NEVER absent: delete batches
/// are single-flight per repository by default
/// ([`kopiur_api::consts::effective_max_concurrent_delete_jobs`]), because
/// parallel bulk deletes against one repository only multiply index loads and
/// write contention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteCaps {
    /// `spec.concurrency.maxConcurrentDeleteJobs`, default 1.
    pub repo: NonZeroUsize,
    /// The cluster-wide `KOPIUR_MAX_CONCURRENT_DELETE_JOBS` backstop (`None` =
    /// uncapped), counted across EVERY repository.
    pub global: Option<NonZeroUsize>,
}

/// [`DeleteAdmissionLedger::admit`]'s answer.
#[derive(Debug)]
pub enum DeleteVerdict {
    /// Create the batch Job now. Hold the guard until the create returns.
    Admit(AdmissionGuard),
    /// Hold this wave. Carries the effective counts (observed plus other waves'
    /// reservations) the decision was taken against.
    Park {
        /// Effective live delete batches against THIS repository.
        repo_live: usize,
        /// Effective live delete batches across every repository.
        global_live: usize,
    },
}

/// The [`AdmissionLedger`] pattern for snapshot-delete batch Jobs: observe →
/// decide → reserve under ONE lock, so concurrently reconciling members of one
/// repository cannot all LIST "no batch running" and each launch one (the ~33
/// concurrent Jobs of issue #477).
///
/// A separate ledger rather than a [`PoolClass`]: delete batches are not in the
/// mover pool (see [`counts_toward_repo_pool`]) and have their own caps, so
/// sharing reservations would let a deletion wave occupy a backup slot. It
/// reuses the pool's reservation primitives and inherits their contracts (the
/// guard releases on every exit, observed Jobs sweep their reservation, and a
/// failover starts empty but can only over-admit, never under-admit).
///
/// One difference: a reservation never counts against the Job it was taken
/// for. Two reconciles of the SAME wave derive the same deterministic Job
/// name, and the second must fall through to the create's `409` dedup rather
/// than park behind its own sibling.
#[derive(Debug, Clone, Default)]
pub struct DeleteAdmissionLedger {
    inner: Arc<Mutex<Reservations>>,
}

impl DeleteAdmissionLedger {
    /// Decide and reserve atomically. `repo_key` is the repository's
    /// [`repo_label`] value and `job_key` the [`job_key`] of the batch Job this
    /// wave would create. `observed` counts LIVE delete batch Jobs, and its
    /// `seen` names every batch Job the LIST returned.
    pub fn admit(
        &self,
        repo_key: &str,
        job_key: &str,
        observed: &ObservedPool,
        caps: DeleteCaps,
    ) -> DeleteVerdict {
        let mut held = lock_reservations(&self.inner);
        sweep_observed(&mut held, &observed.seen);
        let others = |pool: &BTreeSet<String>| pool.iter().filter(|k| *k != job_key).count();
        let repo_live = observed.repo_live + held.get(repo_key).map_or(0, others);
        let global_live = observed.global_live + held.values().map(others).sum::<usize>();
        let at_repo_cap = repo_live >= caps.repo.get();
        let at_global_cap = caps.global.is_some_and(|c| global_live >= c.get());
        if at_repo_cap || at_global_cap {
            return DeleteVerdict::Park {
                repo_live,
                global_live,
            };
        }
        DeleteVerdict::Admit(insert_reservation(
            &mut held,
            &self.inner,
            repo_key,
            job_key,
        ))
    }
}

/// Record one reservation and hand back the guard that releases it.
///
/// The single spelling of "take a slot", shared by [`AdmissionLedger::admit`]
/// and [`AdmissionLedger::reserve`]. Two spellings could drift on the key, and a
/// drifted key is a reservation the sweep can never match — held until its guard
/// drops, and invisible to the dedupe in between.
///
/// Takes the already-held guard, so the caller's decide-and-reserve stays under
/// ONE lock acquisition.
fn insert_reservation(
    held: &mut Reservations,
    inner: &Arc<Mutex<Reservations>>,
    pool_key: &str,
    job_key: &str,
) -> AdmissionGuard {
    held.entry(pool_key.to_string())
        .or_default()
        .insert(job_key.to_string());
    AdmissionGuard {
        inner: Arc::clone(inner),
        pool_key: pool_key.to_string(),
        job_key: job_key.to_string(),
    }
}

/// Drop every reservation whose Job the LIST can now SEE.
///
/// The defensive half of the leak story (the [`AdmissionGuard`] is the primary
/// one). A reservation is a promise that a Job is about to exist; once it DOES
/// exist, the observation counts it and the promise is spent. Sweeping on the
/// Job's existence — not its liveness — is deliberate: a Job already terminal
/// (or TTL-suspended) means the run it stood for is over, so its reservation is
/// stale either way.
fn sweep_observed(held: &mut Reservations, seen: &BTreeSet<String>) {
    if seen.is_empty() {
        return;
    }
    held.retain(|_, pool| {
        pool.retain(|job| !seen.contains(job));
        !pool.is_empty()
    });
}

/// The composed gate step: LIST the pool, then decide-and-reserve under the
/// ledger's lock.
///
/// The two halves are one function because separating them is exactly the bug
/// this closes — a caller that observed, then did something else, then decided,
/// would reopen the window. Every pooled gate goes through here.
///
/// **The uncapped default touches neither the apiserver nor the lock.** Both
/// caps `None` short-circuits to `Admit { reservation: None }` before the LIST,
/// so an install that never asked for a cap pays one branch.
///
/// **INVARIANT: the LIST inside [`observe_live_pool`] must be a quorum read**
/// (no `resourceVersion`/`.at("0")`/`version_match`). [`AdmissionLedger::admit`]
/// releases a run's reservation the moment its Job shows up in
/// `observed.seen`; if that LIST could serve a stale watch-cache view, a
/// just-created Job's reservation could already be dropped while the Job
/// itself stays invisible to the next caller's count — undercounting the pool
/// and reopening the admission race this ledger closed.
pub async fn admit_or_park(
    ctx: &Context,
    pool_key: &str,
    job_key: &str,
    class: PoolClass,
    caps: PoolCaps,
) -> Result<LedgerVerdict> {
    if caps.is_uncapped() {
        return Ok(LedgerVerdict::Admit { reservation: None });
    }
    let observed = observe_live_pool(ctx, pool_key, caps).await?;
    Ok(ctx
        .pool_admissions
        .admit(pool_key, job_key, &observed, class, caps))
}

/// The gate step for [`PoolClass::Restore`]: LIST the pool, then take a
/// reservation under the ledger's lock. **Never parks** — there is no verdict.
///
/// A restore is a recovery in progress, so it is admitted at and over every cap;
/// what it is NOT is invisible. Its slot is occupied from the instant this
/// returns, so a `Snapshot` or replication reconciling concurrently counts the
/// restore even though its Job does not exist yet. Without that, a restore and a
/// backup arriving together at a `maxConcurrentJobs: 1` repository both LIST an
/// empty pool and both launch — the same first-instant window
/// [`AdmissionLedger`] closed for the parkable classes.
///
/// Returns `Option` for one reason only: **the uncapped default touches neither
/// the apiserver nor the lock**, exactly as [`admit_or_park`] does. `None` is
/// "there was no budget to take a slot from", never "this restore was held".
///
/// `job_key` MUST be [`job_key`] over the namespace and the name of the Job this
/// run actually applies — the direct restore's (`{restore}`) or the populator's
/// (`{restore}-populate`). The sweep matches reservations against
/// [`ObservedPool::seen`] by that key, so a mismatched one is a reservation only
/// the guard's `Drop` can clear.
///
/// **INVARIANT: the LIST inside [`observe_live_pool`] must be a quorum read** —
/// see [`admit_or_park`], which this shares the reservation-release story with.
pub async fn reserve_slot(
    ctx: &Context,
    pool_key: &str,
    job_key: &str,
    caps: PoolCaps,
) -> Result<Option<AdmissionGuard>> {
    if caps.is_uncapped() {
        return Ok(None);
    }
    let observed = observe_live_pool(ctx, pool_key, caps).await?;
    Ok(Some(
        ctx.pool_admissions.reserve(pool_key, job_key, &observed),
    ))
}

/// Whether `RepositorySlotAvailable` is present AND `False` on a run's status —
/// i.e. a park is currently standing and must be healed on admission.
///
/// "Only if PRESENT" is the load-bearing half, and it is why this is a
/// three-state question rather than a boolean: a run that was never parked must
/// not GROW a condition it never had, or every backup in every install that
/// never asked for a cap would gain a status field (and a `resourceVersion`
/// bump, and a GitOps diff). The `clear_source_pvc_gate_if_parked` discipline.
///
/// One definition, shared by the `Snapshot` gate and both replication gates: two
/// spellings of "is this parked?" could drift, and the one that drifted would
/// silently stop healing — leaving a launched run permanently reporting that it
/// is queued.
pub fn slot_gate_is_false(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    conditions.iter().any(|c| {
        c.type_ == kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION && c.status == "False"
    })
}

/// How a repository is NAMED in a pool message: `namespace/name` for a
/// namespaced `Repository`, bare `name` for a cluster-scoped one.
///
/// The namespace is not decoration — two `Repository`s of one name in different
/// namespaces are different pools with different caps, so a message that dropped
/// it would send the reader to the wrong object.
pub fn repo_display(r: &RepositoryRef) -> String {
    match &r.namespace {
        Some(ns) => format!("{ns}/{}", r.name),
        None => r.name.clone(),
    }
}

/// The user-facing park message: which repository is saturated, by how much, and
/// the one thing people always ask next — whether a restore is stuck behind it.
///
/// Deliberately free of timestamps, attempt counters and Job names: this string
/// lands in a status condition that is re-written on every parked pass, so
/// anything volatile in it would bump `resourceVersion`, re-trigger the primary
/// watch and hot-loop the reconciler. The global clause is omitted entirely when
/// no global cap is set, rather than rendered as "unlimited" noise.
pub fn waiting_for_slot_message(
    repo_kind: &str,
    repo: &str,
    repo_live: usize,
    global_live: usize,
    caps: PoolCaps,
) -> String {
    let cap = match caps.repo {
        Some(c) => c.get().to_string(),
        // Parked on the global backstop alone: the repository itself is
        // uncapped, so quoting a per-repo denominator would be a lie.
        None => "unlimited".to_string(),
    };
    let global = match caps.global {
        Some(g) => format!(" (global {global_live}/{})", g.get()),
        None => String::new(),
    };
    format!(
        "waiting for a mover slot on {repo_kind} {repo}: {repo_live}/{cap} jobs running{global}; \
         restores are never held"
    )
}

/// Base wait before a parked run re-checks its repository's pool.
///
/// 30s matches the cadence a launched backup polls its Job at, so a freed slot
/// is picked up about as fast as it is released, without a busy loop against the
/// apiserver for a queue that may be minutes long.
///
/// This timer is the ONLY wake-up a parked run gets. A finishing mover Job is
/// owned by the CR that launched it, so its terminal event re-triggers only that
/// CR's reconcile — nothing pushes the runs QUEUED BEHIND it awake. Expect up to
/// [`pool_wait_requeue`]'s window of latency between a slot freeing and the next
/// run taking it.
pub const POOL_WAIT_REQUEUE: std::time::Duration = std::time::Duration::from_secs(30);

/// The parked-run requeue: [`POOL_WAIT_REQUEUE`] plus a deterministic per-object
/// offset over the same window, so `[30s, 60s)`.
///
/// **No RNG**, by the repo's croner-`H` convention: the offset is a hash of
/// `{kind}/{namespace}/{name}`, identical across restarts and across HA
/// replicas. Two things need that. A queue is by definition a set of objects
/// that all became eligible at once, so a flat requeue would re-synchronize the
/// whole queue into one 30s thundering herd against the apiserver every cycle.
/// And a leader failover must not reshuffle who wakes when — with a hash, the
/// new leader computes the same schedule the old one was running.
pub fn pool_wait_requeue(kind: &str, namespace: Option<&str>, name: &str) -> std::time::Duration {
    let seed = format!("{kind}/{}/{name}", namespace.unwrap_or(""));
    // slot_start_unix = 0: there is no schedule slot here, the seed alone
    // spreads objects — the `jittered_transient_requeue` shape.
    POOL_WAIT_REQUEUE + kopiur_api::jitter_offset(&seed, 0, POOL_WAIT_REQUEUE)
}

/// The message for the `True`/`SlotAcquired` heal written when a previously
/// parked run is admitted. Static (no counts): it is terminal for the park
/// episode, and a count in it would churn on every re-admission.
pub fn slot_acquired_message(repo_kind: &str, repo: &str) -> String {
    format!("holding a mover slot on {repo_kind} {repo}")
}

#[cfg(test)]
mod tests;
