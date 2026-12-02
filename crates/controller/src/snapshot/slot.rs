//! Repository mover-Job pool gate (`spec.concurrency.maxConcurrentJobs` + the
//! `KOPIUR_MAX_CONCURRENT_JOBS` backstop) for backups: the admit/park verdict,
//! and the deferred `RepositorySlotAvailable` heal.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, Resource};

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryRef;

use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};

use super::{existing_conditions, park_status, should_run_pool_gate};

/// The pool gate's verdict for one backup reconcile.
///
/// Deliberately NOT `Clone`: it may carry an [`crate::pool::AdmissionGuard`],
/// and a reservation that can be duplicated is a reservation whose release is
/// ambiguous.
#[derive(Debug)]
pub(crate) enum PoolGate {
    /// Launch. `heal` is `true` when a `RepositorySlotAvailable=False` condition
    /// is currently standing and must be flipped to `True` — see
    /// [`fold_slot_heal`] for why the flip is deferred rather than written here.
    Admit {
        /// Whether a standing park must be healed in the Job-creation patch.
        heal: bool,
        /// This run's pool reservation, held until the mover Job exists. `None`
        /// when the gate did not run (a resumed `Running` Snapshot) or the pool
        /// is uncapped — neither took a slot that needs protecting.
        reservation: Option<crate::pool::AdmissionGuard>,
    },
    /// Held behind the pool. The caller returns this `Action` and does nothing
    /// else: no Job, no staging, no credential projection.
    Parked(Action),
}

/// Decide whether this backup may mint its mover Job now.
///
/// Only consulted at first launch ([`should_run_pool_gate`]); a resumed
/// `Running` Snapshot is admitted unconditionally, and no terminal phase reaches
/// here at all.
///
/// On a park this writes `phase: Pending` + `RepositorySlotAvailable=False`
/// (through [`park_status`], which also pins `resolved.repository` so the queued
/// run is attributable), publishes a transition-gated Normal event, and requeues
/// on the deterministic jittered pool cadence. The status write goes through
/// `patch_status_if_changed`, so a second pass with unchanged counts is a true
/// no-op — no `resourceVersion` bump, no watch re-trigger, no hot loop while a
/// long queue drains.
pub(super) async fn pool_gate(
    ctx: &Context,
    api: &Api<Snapshot>,
    backup: &Snapshot,
    name: &str,
    job: &str,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
) -> Result<PoolGate> {
    if !should_run_pool_gate(backup.status.as_ref().and_then(|s| s.phase.as_ref())) {
        return Ok(PoolGate::Admit {
            heal: false,
            reservation: None,
        });
    }
    let caps = crate::pool::PoolCaps {
        repo: kopiur_api::consts::effective_max_concurrent_jobs(repo.concurrency.as_ref()),
        global: ctx.max_concurrent_jobs,
    };
    // The uncapped default: `admit_or_park` short-circuits without a LIST and
    // without touching the admission ledger, so the whole gate is a couple of
    // branches and the produced status is byte-identical to a build without this
    // feature.
    let pinned = repo.repository_ref();
    let existing = existing_conditions(backup);
    match crate::pool::admit_or_park(
        ctx,
        &crate::naming::repo_label(&pinned),
        job,
        crate::pool::PoolClass::Backup,
        caps,
    )
    .await?
    {
        crate::pool::LedgerVerdict::Admit { reservation } => Ok(PoolGate::Admit {
            heal: crate::pool::slot_gate_is_false(&existing),
            reservation,
        }),
        crate::pool::LedgerVerdict::Park {
            repo_live,
            global_live,
        } => {
            let repo_kind = repo_ref.kind.kind_str();
            let message = crate::pool::waiting_for_slot_message(
                repo_kind,
                &crate::pool::repo_display(&pinned),
                repo_live,
                global_live,
                caps,
            );
            let current = serde_json::to_value(&backup.status).ok();
            let wrote = io::patch_status_if_changed(
                api,
                name,
                current.as_ref(),
                park_status(backup, &message, &pinned),
            )
            .await?;
            // Transition-gated: the Event fires once on ENTERING the queue, not
            // on every 30s re-check — a busy repository would otherwise flood
            // `kubectl describe` with identical notices.
            if wrote && !crate::pool::slot_gate_is_false(&existing) {
                io::publish_normal_event(
                    ctx,
                    backup,
                    crate::consts::WAITING_FOR_SLOT_REASON,
                    "WaitForRepositorySlot",
                    &message,
                )
                .await;
                tracing::info!(
                    backup = %name,
                    repository = %repo_ref.name,
                    repo_live,
                    global_live,
                    "parking backup behind the repository mover-Job pool"
                );
            }
            Ok(PoolGate::Parked(Action::requeue(
                crate::pool::pool_wait_requeue(
                    "Snapshot",
                    backup.meta().namespace.as_deref(),
                    name,
                ),
            )))
        }
    }
}

/// Fold the `RepositorySlotAvailable=True`/`SlotAcquired` heal into the
/// Job-creation status patch — the LAST status write of the launch pass.
///
/// **Ordering is the whole point.** Every condition writer in this reconcile
/// seeds its array from `backup`, the reflector's (already stale by then) copy,
/// and a `conditions` patch REPLACES the array. Writing the heal early would
/// have it clobbered by any later writer — and worse, that later writer would
/// resurrect the stale `False` onto a Snapshot whose Job is now running, leaving
/// a launched backup permanently reporting that it is queued. So the heal is
/// decided at the gate and APPLIED here, seeded from a live re-read
/// ([`io::live_conditions_source`]) that already includes whatever the staging
/// and credential writers put there in between.
///
/// Returns `None` when no heal is needed — the overwhelmingly common case (a
/// Snapshot that was never parked), which keeps the Job-creation patch
/// byte-identical to a build without this feature. Also `None` when the object
/// vanished mid-reconcile; there is nothing to patch.
pub(super) async fn fold_slot_heal(
    api: &Api<Snapshot>,
    backup: &Snapshot,
    name: &str,
    pinned: &RepositoryRef,
    heal: bool,
) -> Option<Vec<Condition>> {
    if !heal {
        return None;
    }
    let live = io::live_conditions_source(api, name, backup).await?;
    let existing = existing_conditions(&live);
    // Re-check against the LIVE array: another writer (or a racing replica) may
    // already have healed it, and re-writing an unchanged condition is churn.
    slot_heal_conditions(&existing, pinned, backup.meta().generation)
}

/// The pure core of the heal: the conditions array that clears a standing
/// `RepositorySlotAvailable=False`, or `None` when no park is standing (so the
/// caller writes nothing at all and the status stays byte-identical to a build
/// without the pool gate).
pub(crate) fn slot_heal_conditions(
    existing: &[Condition],
    pinned: &RepositoryRef,
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    if !crate::pool::slot_gate_is_false(existing) {
        return None;
    }
    Some(io::upsert_condition(
        existing,
        crate::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION,
        true,
        crate::consts::SLOT_ACQUIRED_REASON,
        &crate::pool::slot_acquired_message(
            pinned.kind.kind_str(),
            &crate::pool::repo_display(pinned),
        ),
        generation,
    ))
}

/// Which repository an IN-FLIGHT backup must heal its slot condition against,
/// or `None` when there is nothing to heal.
///
/// Pure and IO-free by design — it is the fast path that keeps
/// [`heal_slot_condition_in_flight`] free for the overwhelming majority of runs
/// (every backup that was never parked). The repository comes from
/// `status.resolved.repository`, which both the park write and the Job-creation
/// patch pin, so no recipe resolution is needed here; a run with a standing park
/// but no pin (impossible via either writer) is left alone rather than guessed at.
pub(crate) fn in_flight_heal_target(backup: &Snapshot) -> Option<RepositoryRef> {
    let status = backup.status.as_ref()?;
    if !crate::pool::slot_gate_is_false(&status.conditions) {
        return None;
    }
    status.resolved.as_ref()?.repository.clone()
}

/// Re-attempt the admission heal from the IN-FLIGHT arm — the mirror of
/// `replication_run::heal_replication_slot_condition`, for backups.
///
/// **Why the launch-path heal is not enough.** [`fold_slot_heal`] rides the
/// Job-creation status patch, which is issued AFTER `apply_mover_objects` has
/// already created the Job. If that patch fails, the Job exists but the CR still
/// says `RepositorySlotAvailable=False`, and every later reconcile returns at the
/// "Job exists, non-terminal" branch (`observe::job_in_flight`) — it never reaches the pool gate
/// again, so nothing ever clears the park. The consequences are all real
/// misreporting, not cosmetics: `kopiur_snapshot_waiting_for_slot` keeps counting
/// a running backup as queued, `KopiurSnapshotWaitingForSlot` false-pages after
/// 30m, and `concurrencyPolicy: Replace` reads the child as parked and degrades
/// to `ReplacementHeld` instead of replacing it. Re-attempting here closes the
/// window to one requeue.
///
/// Called LAST in the arm, after the `Running` patch, for the reason
/// [`fold_slot_heal`] documents: a `conditions` patch REPLACES the array and the
/// `Running` writer seeds from the reconcile's stale copy, so a heal written
/// before it would simply be clobbered. The array written here is seeded from a
/// live re-read for the same reason.
///
/// Best-effort by contract: the Job is already running, and failing the reconcile
/// over a cosmetic condition flip would only re-run the arm against the same
/// state. Costs nothing when there is nothing to heal — [`in_flight_heal_target`]
/// answers from the object already in hand, before any IO.
pub(super) async fn heal_slot_condition_in_flight(
    api: &Api<Snapshot>,
    backup: &Snapshot,
    name: &str,
) {
    let Some(pinned) = in_flight_heal_target(backup) else {
        return;
    };
    let Some(conditions) = fold_slot_heal(api, backup, name, &pinned, true).await else {
        return;
    };
    if let Err(e) =
        io::patch_status(api, name, serde_json::json!({ "conditions": conditions })).await
    {
        tracing::debug!(
            backup = %name,
            error = %e,
            "could not clear stale RepositorySlotAvailable=False; will retry"
        );
    }
}
