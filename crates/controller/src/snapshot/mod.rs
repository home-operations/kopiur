//! The `Snapshot` reconciler — the heart of the ADR §5.5 thesis.
//!
//! Two paths:
//! 1. **Normal reconcile** (produced backups): add the `kopiur.home-operations.com/snapshot-cleanup`
//!    finalizer, create a mover `Job` + `ConfigMap` (work spec), watch it to a
//!    terminal state, copy stats/phase into `status`, and reap (owner-ref GC).
//! 2. **Deletion** (finalizer present, `deletionTimestamp` set): run the
//!    EXHAUSTIVE [`plan_deletion`] decision, execute its IO, then remove the
//!    finalizer.
//!
//! [`plan_deletion`] is a pure function over [`DeletionFacts`] returning a
//! [`DeletionPlan`]. It is the single most important thing to get right and is
//! exhaustively unit-tested — every `match` over `DeletionPolicy`,
//! `ScheduleDeletePolicy`, `NamespaceDeletePolicy`, `OwnerState`, and
//! `BreakerState` has **no** `_ =>` arm, so a new variant of any of them cannot
//! compile until handled (SKILL thesis).
//!
//! The reconcile is split by responsibility: this file holds the entry point and
//! the thin dispatcher [`reconcile_inner`]; `origin` gates catalog rows,
//! `terminal` drives the one-shot terminal arms, `observe` watches an existing
//! mover Job, and the `launch*` modules mint a new one. Deletion lives in
//! `deletion`/`deletion_facts` and the batched `snapdel_*` modules, `spec.pin`
//! in `pin`/`pin_jobs`.

use std::sync::Arc;
use std::time::Duration;

use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;
use kopiur_api::common::FailureBlock;

use crate::consts::SNAPSHOT_CLEANUP_FINALIZER;
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io;

mod batch;
mod build;
mod plan;
mod stage_cleanup;

pub use batch::*;
pub(crate) use build::*;
pub use plan::*;

mod cache_claim;
mod deletion;
mod deletion_blockers;
mod deletion_facts;
mod finalize;
mod hooks;
mod launch;
mod launch_creds;
mod launch_gates;
mod launch_identity;
mod launch_job;
mod launch_mover;
mod launch_site;
mod launch_staging;
mod observe;
mod origin;
mod pin;
mod pin_jobs;
mod reap;
mod recipe;
mod security;
mod slot;
mod snapdel_admit;
mod snapdel_drive;
mod snapdel_fire;
mod snapdel_jobs;
mod snapdel_server;
mod source_pvc;
mod terminal;
mod undeleted;

use cache_claim::*;
use deletion::*;
pub(crate) use deletion_blockers::*;
pub(crate) use deletion_facts::*;
use finalize::*;
use hooks::*;
use launch::*;
use launch_creds::*;
use launch_gates::*;
use launch_identity::*;
use launch_job::*;
use launch_mover::*;
pub(crate) use launch_site::*;
pub(crate) use launch_staging::*;
pub(crate) use observe::*;
use origin::*;
use pin::*;
pub(crate) use pin_jobs::*;
use reap::*;
use recipe::*;
use security::*;
pub(crate) use slot::*;
use snapdel_admit::*;
use snapdel_drive::*;
use snapdel_fire::*;
pub(crate) use snapdel_jobs::*;
use snapdel_server::*;
pub(crate) use source_pvc::*;
use stage_cleanup::*;
use terminal::*;
pub use undeleted::*;

#[cfg(test)]
mod tests;

/// The reconciler's production sources (paths relative to `src/`), for the
/// source-text guards elsewhere in the crate that scan it
/// (`io::tests::work_gate_parks`, `io::tests::stale_work_condition_clear`,
/// `snapshot::tests::snapdel_cache_and_throttle`). A new file in this module
/// belongs here — `snapshot::tests::production_sources` fails until it is.
///
/// The launch pipeline comes FIRST and in pass order (the order
/// `launch::launch_admitted` calls its steps, each file keeping its functions
/// in that order): the #464 ordering guard compares FIRST occurrences, so the
/// files are concatenated in this order.
#[cfg(test)]
pub(crate) const PRODUCTION_SOURCES: &[(&str, &str)] = &[
    ("snapshot/launch.rs", include_str!("launch.rs")),
    (
        "snapshot/launch_identity.rs",
        include_str!("launch_identity.rs"),
    ),
    ("snapshot/launch_mover.rs", include_str!("launch_mover.rs")),
    ("snapshot/launch_creds.rs", include_str!("launch_creds.rs")),
    ("snapshot/hooks.rs", include_str!("hooks.rs")),
    (
        "snapshot/launch_staging.rs",
        include_str!("launch_staging.rs"),
    ),
    ("snapshot/launch_job.rs", include_str!("launch_job.rs")),
    ("snapshot/batch.rs", include_str!("batch.rs")),
    ("snapshot/batch/claims.rs", include_str!("batch/claims.rs")),
    (
        "snapshot/batch/classify.rs",
        include_str!("batch/classify.rs"),
    ),
    ("snapshot/batch/fire.rs", include_str!("batch/fire.rs")),
    ("snapshot/batch/job.rs", include_str!("batch/job.rs")),
    (
        "snapshot/batch/pending.rs",
        include_str!("batch/pending.rs"),
    ),
    ("snapshot/batch/server.rs", include_str!("batch/server.rs")),
    ("snapshot/build.rs", include_str!("build.rs")),
    ("snapshot/build/holds.rs", include_str!("build/holds.rs")),
    (
        "snapshot/build/identity.rs",
        include_str!("build/identity.rs"),
    ),
    ("snapshot/build/meta.rs", include_str!("build/meta.rs")),
    ("snapshot/build/run.rs", include_str!("build/run.rs")),
    ("snapshot/cache_claim.rs", include_str!("cache_claim.rs")),
    ("snapshot/deletion.rs", include_str!("deletion.rs")),
    (
        "snapshot/deletion_blockers.rs",
        include_str!("deletion_blockers.rs"),
    ),
    (
        "snapshot/deletion_facts.rs",
        include_str!("deletion_facts.rs"),
    ),
    ("snapshot/finalize.rs", include_str!("finalize.rs")),
    ("snapshot/launch_gates.rs", include_str!("launch_gates.rs")),
    ("snapshot/launch_site.rs", include_str!("launch_site.rs")),
    ("snapshot/mod.rs", include_str!("mod.rs")),
    ("snapshot/observe.rs", include_str!("observe.rs")),
    ("snapshot/origin.rs", include_str!("origin.rs")),
    ("snapshot/pin.rs", include_str!("pin.rs")),
    ("snapshot/pin_jobs.rs", include_str!("pin_jobs.rs")),
    ("snapshot/plan.rs", include_str!("plan.rs")),
    ("snapshot/plan/breaker.rs", include_str!("plan/breaker.rs")),
    (
        "snapshot/plan/deletion.rs",
        include_str!("plan/deletion.rs"),
    ),
    (
        "snapshot/plan/placement.rs",
        include_str!("plan/placement.rs"),
    ),
    (
        "snapshot/plan/resolved.rs",
        include_str!("plan/resolved.rs"),
    ),
    ("snapshot/plan/run.rs", include_str!("plan/run.rs")),
    ("snapshot/plan/status.rs", include_str!("plan/status.rs")),
    ("snapshot/reap.rs", include_str!("reap.rs")),
    ("snapshot/recipe.rs", include_str!("recipe.rs")),
    ("snapshot/security.rs", include_str!("security.rs")),
    ("snapshot/slot.rs", include_str!("slot.rs")),
    (
        "snapshot/snapdel_drive.rs",
        include_str!("snapdel_drive.rs"),
    ),
    (
        "snapshot/snapdel_admit.rs",
        include_str!("snapdel_admit.rs"),
    ),
    ("snapshot/snapdel_fire.rs", include_str!("snapdel_fire.rs")),
    ("snapshot/snapdel_jobs.rs", include_str!("snapdel_jobs.rs")),
    (
        "snapshot/snapdel_server.rs",
        include_str!("snapdel_server.rs"),
    ),
    ("snapshot/source_pvc.rs", include_str!("source_pvc.rs")),
    (
        "snapshot/stage_cleanup.rs",
        include_str!("stage_cleanup.rs"),
    ),
    ("snapshot/terminal.rs", include_str!("terminal.rs")),
    ("snapshot/undeleted.rs", include_str!("undeleted.rs")),
];

/// Steady-state requeue for a **terminal** `Snapshot` (Succeeded/Failed/Discovered
/// and the settled pin/reap tails). These re-reconciles are pure no-ops — every
/// cleanup transition is one-shot-stamped — so the interval is a straight
/// reconcile-QPS lever with no behavior change (issue #249). At 600s a fleet of
/// ~5k terminal CRs pinned ~8 no-op reconciles/second forever; 45 min cuts that by
/// ~4.5×. Kept under an hour so a stuck-but-terminal CR still self-checks a couple
/// of times per hour. Active work (pin spawn, staging, Job polling) keeps its own
/// short requeues — only the terminal steady state is slowed here.
const TERMINAL_SNAPSHOT_STEADY_REQUEUE: Duration = Duration::from_secs(45 * 60);

/// Requeue for a `Snapshot` held on a phase string this build cannot interpret
/// (`SnapshotPhase::Unknown`, i.e. version skew). Deliberately a requeue rather
/// than `await_change()`: nothing about the OBJECT has to change for this to
/// resolve — finishing the operator rollout does — so the reconciler re-checks
/// periodically and re-emits its warning instead of going quiet forever.
const UNKNOWN_PHASE_HOLD_REQUEUE: Duration = Duration::from_secs(10 * 60);

/// Reconcile a `Snapshot`.
///
/// IO is intentionally thin here: the decision logic ([`plan_deletion`],
/// [`effective_deletion_policy`], the job builders in [`crate::jobs`]) is pure
/// and unit-tested; this function wires those decisions to the cluster.
#[tracing::instrument(skip(backup, ctx), fields(kind = "Snapshot", namespace = %backup.namespace().unwrap_or_default(), name = %backup.name_any()))]
pub async fn reconcile(backup: Arc<Snapshot>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the Snapshot reflector completed its initial
    // LIST (the applier gates reconciles on `store.wait_until_ready()`), so the
    // mass-deletion breaker's per-repo pending count is safe to trust from here on.
    // This is the RELIABLE synced signal — see `Context::mark_snapshot_synced`.
    ctx.mark_snapshot_synced();
    let start = std::time::Instant::now();
    // #887: a child the apiserver rejected is surfaced as a non-terminal
    // `Stalled=True`, and cleared once a pass applies it.
    let result = crate::io::surface_child_rejection_in_namespace(
        &ctx.client,
        backup.as_ref(),
        // Boxed: the pass's future is large, and moving it through the
        // wrapper by value would put a copy of it on the stack.
        Box::pin(reconcile_inner(&backup, &ctx)),
    )
    .await;
    let result = io::surface_unreadable_repository(
        &ctx.client,
        backup.as_ref(),
        held_condition(&backup),
        result,
    )
    .await;
    ctx.metrics
        .record_reconcile("Snapshot", start.elapsed().as_secs_f64());
    result
}

/// Which condition says that this Snapshot's repository cannot be used. A finished
/// backup stays `Ready`: only its pin can still need the repository. A deleted one is
/// waiting for the repository, whatever its run came to.
fn held_condition(backup: &Snapshot) -> io::HeldCondition {
    use kopiur_api::SnapshotPhase as P;
    if backup.metadata.deletion_timestamp.is_some() {
        return io::HeldCondition::Ready;
    }
    match backup.status.as_ref().and_then(|s| s.phase.as_ref()) {
        Some(P::Succeeded | P::Discovered | P::Unchanged) => {
            io::HeldCondition::Only(crate::consts::PINNED_CONDITION)
        }
        Some(P::Pending | P::Running | P::Failed | P::Deleting | P::Unknown(_)) | None => {
            io::HeldCondition::Ready
        }
    }
}

/// The `policy` label for a Snapshot's completion counter: `spec.policyRef.name`,
/// or `None` for a discovered snapshot (no policyRef) so the label is omitted.
fn backup_policy(backup: &Snapshot) -> Option<&str> {
    backup.spec.policy_ref.as_ref().map(|p| p.name.as_str())
}

/// Whether the Snapshot's kstatus `Stalled` condition is already `True` — i.e. the
/// controller has finalized this terminal failure's conditions. A mover-stamped
/// `Failed` has no such condition (the mover writes only `phase`), which is the seam
/// the TerminalFailed heal + completion count keys on.
fn snapshot_stalled(backup: &Snapshot) -> bool {
    // A standing child rejection (#887) is `Stalled=True` too, but it is a
    // retry in progress, not a finalized terminal failure.
    backup
        .status
        .as_ref()
        .is_some_and(|s| io::terminally_stalled(&s.conditions))
}

/// Whether a Snapshot's failure looks repository-shaped (the backend, not the
/// source, is the likely culprit) — the gate for nudging the repository to
/// re-probe. True when the failing op was the repository connect, or the
/// error class is RepositoryUnavailable whatever the op. A source-level
/// failure (bad PVC path → NotFound on `snapshot create`) must NOT nudge:
/// the probe would succeed anyway, but the nudge churn is pointless (#345).
///
/// `None` (no `status.failure` at all — e.g. a controller-stamped
/// `MoverJobFailed` where the mover never PATCHed a failure block) is
/// fail-safe **true**: with no evidence the failure was source-level, still
/// nudge — the nudge is cheap, rate-limited, and Ready-gated internally.
///
/// The classification itself lives in [`crate::failure`], shared with the
/// Restore reconciler's retry decision so the two can never disagree.
pub(crate) fn repository_shaped_failure(failure: Option<&FailureBlock>) -> bool {
    crate::failure::failure_shape(failure).nudges_repository()
}

/// The heal message for a mover-stamped terminal failure. Derived ONLY from
/// `status.failure` fields (op + class — never timestamps or stderr), so
/// repeated reconciles of the same outcome produce a byte-identical message
/// and the `patch_status_if_changed` guard stays a true no-op.
fn mover_failed_message(failure: Option<&FailureBlock>) -> String {
    match failure {
        Some(f) => {
            let class = &f.kopia_error_class;
            match f.op.as_deref() {
                Some(op) => format!(
                    "the backup failed ({op}, {class}): see status.failure and the mover \
                     Job/pod logs"
                ),
                None => format!(
                    "the backup failed ({class}): see status.failure and the mover \
                     Job/pod logs"
                ),
            }
        }
        None => "the backup failed; see status.failure and the mover Job/pod logs".to_string(),
    }
}

/// One reconcile pass's view of the `Snapshot` it drives: the object, its
/// coordinates, and the mover site the run pinned. Built once at the top of
/// [`reconcile_inner`] and borrowed by every phase below it.
struct Pass<'a> {
    ctx: &'a Context,
    backup: &'a Snapshot,
    api: Api<Snapshot>,
    namespace: String,
    name: String,
    uid: String,
    /// Where this run's mover Job and staged PVC live, as the run pinned it. Every
    /// path that only observes or cleans up reads THIS, never the repository's
    /// live `execution`: the repository may have been edited or deleted since.
    pinned_site: io::MoverSite,
}

impl<'a> Pass<'a> {
    fn new(backup: &'a Snapshot, ctx: &'a Context) -> Result<Self> {
        let namespace = backup
            .namespace()
            .ok_or_else(|| Error::Invariant("Snapshot has no namespace".into()))?;
        let name = backup.name_any();
        let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &namespace);
        let uid = backup.uid().unwrap_or_default();
        let pinned_site = io::MoverSite::pinned(
            backup.status.as_ref().and_then(|s| s.job.as_ref()),
            &namespace,
            &name,
        );
        Ok(Self {
            ctx,
            backup,
            api,
            namespace,
            name,
            uid,
            pinned_site,
        })
    }

    /// The bindings every phase reads, in the shape the phase bodies use:
    /// `(ctx, backup, api, namespace, name)`.
    fn parts(&self) -> (&'a Context, &'a Snapshot, &Api<Snapshot>, &str, &str) {
        (
            self.ctx,
            self.backup,
            &self.api,
            &self.namespace,
            &self.name,
        )
    }

    /// The staged-source cleanup scope on the PINNED site.
    fn stage(&self) -> StageScope<'_> {
        StageScope {
            ctx: self.ctx,
            backup: self.backup,
            namespace: &self.namespace,
            name: &self.name,
            site: &self.pinned_site,
            uid: &self.uid,
        }
    }
}

/// The thin dispatcher: deletion, origin gating, the finalizer, the one-shot
/// terminal arms, the existing-Job observer, and finally the launch — each a
/// phase that either ends the pass with an `Action` or hands on to the next.
async fn reconcile_inner(backup: &Snapshot, ctx: &Context) -> Result<Action> {
    let origin = resolve_origin(backup);
    let policy = effective_deletion_policy(backup.spec.deletion_policy, origin);
    let pass = Pass::new(backup, ctx)?;

    if backup.metadata.deletion_timestamp.is_some() {
        // `policy` is already conservative for an unparseable origin
        // (`effective_deletion_policy(_, None)` = forced Retain): the finalizer
        // releases the CR without ever contacting the repository.
        return handle_deletion(backup, ctx, &pass.api, &pass.namespace, &pass.name, policy).await;
    }

    // An origin marker this build cannot parse (a typo, a forged label, or a
    // row written by a NEWER operator during version skew): warn and HOLD —
    // never fall through to the backup-run machinery (the old behavior folded
    // unknown to Manual, which minted a mover Job for a foreign row). Inert on
    // purpose: no finalizer, no phase pin, no Job — just surface it and keep
    // re-checking at the steady cadence in case a newer writer completes it.
    let Some(origin) = origin else {
        return Ok(hold_unrecognized_origin(&pass));
    };

    // Exhaustive over `Origin` (ADR §5.5): `Discovered`, `Adopted`, and
    // `Replicated` rows are catalog history, not runs, and must return BEFORE
    // any of the backup-run machinery below (`run_decision`, post-hooks,
    // staged reap, pin jobs) — `Scheduled`/`Manual` are the only origins that
    // ever mint a mover Job, so they fall through to it.
    if let Some(action) = pin_catalog_origin(&pass, origin).await? {
        return Ok(action);
    }

    // Ensure the snapshot-cleanup finalizer before doing any work that creates a
    // snapshot, so a delete during the run still triggers cleanup.
    if io::ensure_finalizer(&pass.api, backup, SNAPSHOT_CLEANUP_FINALIZER).await? {
        // Requeue so the next pass sees the finalizer.
        return Ok(Action::requeue(Duration::from_secs(1)));
    }

    // One-shot discipline (see [`run_decision`]): a terminal Snapshot must never
    // mint another mover Job — the TTL-reaped Job's deletion event would
    // otherwise re-create it and re-run the backup, forever. This also covers
    // the hook-failure case (ADR §4.8): a hook abort is `Failed`, and without
    // the gate the next reconcile would re-run side-effecting hooks
    // (quiesce/exec) or resurrect the Failed phase to Succeeded — the fix lives
    // in the SnapshotPolicy, and a NEW Snapshot picks it up.
    if let Some(action) = drive_run_decision(&pass, origin).await? {
        return Ok(action);
    }

    // If the owned mover Job already reached a terminal state, copy phase/stats
    // into status (controller-as-source-of-truth for phase) and stop running.
    if let Some(action) = observe_mover_job(&pass, origin).await? {
        return Ok(action);
    }

    // No Job yet: resolve the recipe and create the mover Job + ConfigMap.
    launch_run(&pass, origin).await
}

/// `error_policy` for the `Snapshot` controller.
pub fn error_policy(backup: Arc<Snapshot>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("Snapshot", backup.as_ref(), err, &ctx)
}
