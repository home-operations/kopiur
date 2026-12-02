//! `concurrencyPolicy: Replace`: the pure [`replace_plan`] truth table
//! (including both refuse-to-fire cases), the live re-check before a cancel,
//! and the IO that stops a replaced run's mover and removes its CR.

use chrono::{DateTime, Utc};
use kube::{Api, ResourceExt};

use kopiur_api::snapshot::PrunedBy;
use kopiur_api::{Snapshot, SnapshotSchedule};

#[cfg(doc)]
use super::classify_active_runs;
#[cfg(doc)]
use super::fire::slot_fire_blocked_by_terminating;
use super::runs::UnreadableRun;
use crate::context::Context;
use crate::error::Result;
use crate::io;

/// What `concurrencyPolicy: Replace` must do with a due slot, given this
/// schedule's children. Four outcomes, because "cancel the old one" has two
/// distinct ways of being the wrong move — and both must stop the fire, not
/// just skip the deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacePlan {
    /// Nothing unfinished is in flight — fire normally, delete nothing.
    Clear,
    /// Delete exactly these children (sorted, so a fire is deterministic
    /// regardless of LIST/store order), then fire.
    Delete(Vec<String>),
    /// A child sits at a phase THIS build cannot read. Fail closed exactly like
    /// [`classify_active_runs`]: never delete what cannot be classified — the
    /// run may be live, written by a newer operator. Handled like `Forbid`'s
    /// hold (the `ScheduleRunnable=False` gate), so the operator sees the wedge
    /// instead of `Replace` silently destroying an in-flight newer-operator run.
    BlockedUnreadable(UnreadableRun),
    /// A child is parked behind its repository's mover-Job concurrency cap
    /// ([`kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `False`),
    /// carrying its name. Such a child is QUEUED, not running: deleting it
    /// would free nothing and the replacement would immediately park in the
    /// same queue — a delete-mint-park livelock that burns a CR per slot and
    /// never makes progress — while minting a sibling beside it is precisely
    /// the pileup the cap exists to prevent. So `Replace` degrades to
    /// `Forbid`-like behavior while the pool is saturated: no deletes, no fire,
    /// wait for the slot. Self-clears the moment the pool drains.
    HeldByParkedRun(String),
}

/// **Pure.** Whether `snapshot` was created strictly BEFORE `slot` — i.e. it
/// belongs to an earlier slot and is therefore a legitimate replacement victim.
/// A missing `creationTimestamp` answers `false` (fail closed: an undatable row
/// is never cancelled). See [`replace_plan`] for why this cut is exact.
fn created_before_slot(snapshot: &Snapshot, slot: DateTime<Utc>) -> bool {
    snapshot
        .creation_timestamp()
        .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        .is_some_and(|created| created < slot)
}

/// **Pure.** Whether a `Snapshot` is parked behind its repository's mover-Job
/// concurrency cap — i.e. it holds
/// [`REPOSITORY_SLOT_AVAILABLE_CONDITION`](kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION)
/// at `False`. Callers scope this to the UNFINISHED, non-terminating children:
/// a long-finished run whose last recorded conditions still carry a stale
/// `False` must never hold a schedule shut forever.
fn parked_behind_slot(snapshot: &Snapshot) -> bool {
    snapshot
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .any(|c| {
            c.type_ == kopiur_api::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION
                && c.status == "False"
        })
}

/// **Pure.** Decide what `concurrencyPolicy: Replace` does with a due slot,
/// from this schedule's `Snapshot` children. Split from the IO so the whole
/// truth table — including both refuse-to-fire cases — is unit-tested without
/// a cluster, exactly like [`classify_active_runs`] beside it.
///
/// "Unfinished" is the SAME set the concurrency gate uses (`None` / `Pending` /
/// `Running`), matched exhaustively so a new phase must state which side of the
/// replacement it falls on before this compiles. Rows already terminating
/// (`deletionTimestamp` set) are skipped — they are on their way out and
/// re-deleting them is a no-op that would only pad the event.
///
/// **Precedence is fail-closed first.** An `Unknown` phase short-circuits to
/// [`ReplacePlan::BlockedUnreadable`] even when known-unfinished (or parked)
/// children are also present: the unreadable row is the one that needs a human,
/// and deleting its siblings while it is un-classifiable would be acting on a
/// half-understood picture. A parked child then wins over the delete set for
/// the livelock reason in [`ReplacePlan::HeldByParkedRun`].
///
/// ## `slot` is a data-safety filter, not a convenience
///
/// `Replace` must only ever cancel runs from a PREVIOUS slot. Without this
/// filter a **retried** fire silently eats its own output: if the first attempt
/// minted the child and then failed before the status patch landed (a mid
/// fan-out error, or a 409 on the status patch), the pin is still un-advanced,
/// so the retry re-enters with `disposition == Fire`, sees its own brand-new
/// `Pending` child as "an in-flight run", kills that child's mover Job, deletes
/// the CR — and then [`slot_fire_blocked_by_terminating`] skips the re-fire
/// because the slot twin is terminating. The eventual status patch still stamps
/// the slot as fired. Net effect: the slot is recorded as run and **no backup
/// exists**. Silent data loss, once per retried fire.
///
/// The cut is `creationTimestamp >= slot` and it is exact, not heuristic: a fire
/// re-pins `nextSchedule` via `next_fire(.., after = now, ..)`, which is always
/// strictly LATER than the `now` at which that fire minted its children (cron
/// occurrences are minute-granular and jitter only adds). So every child of an
/// earlier slot was created strictly before the currently-pinned `slot`
/// instant, and every child of THIS slot at or after it — including a
/// late-firing catch-up slot, whose successor pin is computed from `now`, not
/// from the slot.
///
/// A child with **no** `creationTimestamp` is skipped too (fail closed): an
/// undatable row cannot be proven to belong to a previous slot, and the cost of
/// being wrong is asymmetric — wrongly skipping degrades `Replace` to `Allow`
/// for one slot, wrongly deleting destroys a run.
pub fn replace_plan(items: &[Snapshot], slot: DateTime<Utc>) -> ReplacePlan {
    use kopiur_api::SnapshotPhase;
    let mut victims: Vec<String> = Vec::new();
    let mut parked: Option<String> = None;
    for b in items {
        if b.metadata.deletion_timestamp.is_some() {
            continue;
        }
        // Never cancel this slot's own output (see the doc above). Applied
        // BEFORE the phase match so a retry's own child cannot even raise the
        // unreadable/parked holds — it is not a "previous run" at all, and the
        // re-fire's server-side apply converges on it idempotently.
        if !created_before_slot(b, slot) {
            continue;
        }
        let unfinished = match b.status.as_ref().and_then(|s| s.phase.as_ref()) {
            None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
            Some(
                SnapshotPhase::Succeeded
                | SnapshotPhase::Failed
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered
                | SnapshotPhase::Unchanged,
            ) => false,
            // Fail CLOSED, and louder than every other outcome: this build
            // cannot tell whether the run is live, so it must neither delete it
            // nor mint beside it. Reports the FIRST such child (matching
            // `classify_active_runs`) so the two gates name the same object.
            Some(SnapshotPhase::Unknown(raw)) => {
                return ReplacePlan::BlockedUnreadable(UnreadableRun {
                    snapshot: b.name_any(),
                    phase: raw.clone(),
                });
            }
        };
        if !unfinished {
            continue;
        }
        if parked.is_none() && parked_behind_slot(b) {
            parked = Some(b.name_any());
        }
        victims.push(b.name_any());
    }
    if let Some(name) = parked {
        return ReplacePlan::HeldByParkedRun(name);
    }
    if victims.is_empty() {
        return ReplacePlan::Clear;
    }
    victims.sort();
    ReplacePlan::Delete(victims)
}

/// **Pure.** Whether a victim read LIVE is still cancellable: it must exist, not
/// already be terminating, and still be unfinished (`None` / `Pending` /
/// `Running` — the same set [`replace_plan`] selects on, matched exhaustively so
/// a new phase must state its answer here too).
///
/// The phase re-check is the point. `replace_plan` runs against a possibly
/// store-derived slice, and a `Running` victim can commit its kopia snapshot and
/// flip to `Succeeded` in the window between that selection and this delete.
/// Existence-and-not-terminating alone would happily cancel it — deleting the CR
/// of a **completed** backup and leaving its kopia snapshot unreferenced. This
/// collapses that window to the sub-millisecond gap between this GET and the
/// delete below.
///
/// `Unknown` answers `false` for the usual reason: never destroy a run whose
/// phase this build cannot interpret.
pub(super) fn still_replaceable(live: Option<&Snapshot>) -> bool {
    use kopiur_api::SnapshotPhase;
    let Some(row) = live else {
        return false;
    };
    if row.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match row.status.as_ref().and_then(|s| s.phase.as_ref()) {
        None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
        Some(
            SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged
            | SnapshotPhase::Unknown(_),
        ) => false,
    }
}

/// Execute a [`ReplacePlan::Delete`]: cancel each victim run, then report the
/// names actually removed (a victim the live read says is gone, terminating, or
/// already finished is skipped and never appears in the Event).
///
/// Per victim, in this order:
///
/// 1. **Live-verify** (#382 C2): `children` may be reflector-store-derived —
///    trust the cache to SELECT, verify live before DESTROYING. A row that
///    vanished, started terminating, **or has since finished** is skipped, so a
///    stale store cannot re-delete an already-replaced run nor cancel a run that
///    completed after the snapshot was taken ([`still_replaceable`]).
/// 2. **Delete the mover Job first.** The Job carries the SAME name as its
///    `Snapshot` (see `snapshot::launch`'s `apply_mover_objects`). This is a
///    BACKGROUND delete (matching every other `delete_mover_run` caller), so the
///    pod is reaped asynchronously rather than synchronously — the guarantee is
///    ordering, not instantaneous death. What it buys is that the Job is
///    explicitly targeted *before* the CR goes away: deleting the CR first would
///    leave the mover's teardown entirely to ownerRef GC, and the `Snapshot`
///    finalizer releases immediately while `status.snapshot` is absent (the
///    normal mid-run state), so the CR can be fully gone with nothing having
///    asked the mover to stop.
/// 3. **Stamp then delete the CR** with [`PrunedBy::ReplacedRun`], so the
///    finalizer classifies this as an OPERATOR prune. A bare delete would
///    classify EXTERNAL and every `Replace` fire would push the repository's
///    mass-deletion breaker toward tripping.
///
/// Every step is 404-tolerant (a victim that vanished mid-loop is a no-op
/// success); a non-404 failure propagates so the reconcile retries WITHOUT
/// having minted the replacement.
///
/// Note what this does **not** reclaim: a killed mid-run mover may have left
/// partial upload data (and, if it checkpointed, an incomplete manifest) in the
/// repository. There is no committed kopia snapshot (`status.snapshot` is
/// unset), so the finalizer has nothing to delete; those blobs are reclaimed by
/// kopia's blob garbage collection during `Maintenance`, not here.
pub(super) async fn replace_active_runs(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
    api: &Api<Snapshot>,
    victims: &[String],
) -> Result<Vec<String>> {
    let mut deleted: Vec<String> = Vec::new();
    for name in victims {
        let live = api.get_opt(name).await?;
        if !still_replaceable(live.as_ref()) {
            tracing::debug!(
                schedule = %schedule.name_any(), snapshot = %name,
                "skipping replacement victim: gone, terminating, or no longer in flight on live verify"
            );
            continue;
        }
        stop_replaced_mover(ctx, namespace, name, live.as_ref()).await?;
        io::annotate_then_delete_snapshot(api, name, PrunedBy::ReplacedRun).await?;
        tracing::info!(
            schedule = %schedule.name_any(), snapshot = %name,
            "cancelled an in-flight run (concurrencyPolicy: Replace)"
        );
        deleted.push(name.clone());
    }
    // ONE Event per fire listing every name — a per-victim Event would multiply
    // a fan-out schedule's slot into an event storm, and this is a single
    // transition (this slot replaced those runs), not N independent facts.
    if !deleted.is_empty() {
        io::publish_normal_event(
            ctx,
            schedule,
            "ReplacedActiveRun",
            "ReplaceInFlightRun",
            &format!(
                "cancelled {} running backup(s) to replace them (concurrencyPolicy: Replace): \
                 {}.",
                deleted.len(),
                deleted.join(", ")
            ),
        )
        .await;
    }
    Ok(deleted)
}

/// Stop the mover of a run being replaced, wherever that run put it.
///
/// A centrally executed run's Job is in the operator namespace, under the name
/// its status pinned. An in-namespace run's Job carries the Snapshot's own name;
/// in the operator namespace a Job of that name can instead be another
/// Snapshot's central Job, which is not this run's to stop.
async fn stop_replaced_mover(
    ctx: &Context,
    namespace: &str,
    name: &str,
    live: Option<&Snapshot>,
) -> Result<()> {
    let site = io::MoverSite::pinned(
        live.and_then(|s| s.status.as_ref())
            .and_then(|s| s.job.as_ref()),
        namespace,
        name,
    );
    match &site {
        io::MoverSite::InNamespace => {
            let theirs = io::is_another_runs_central_job(
                &ctx.client,
                ctx.operator_namespace.as_deref(),
                namespace,
                name,
            )
            .await?;
            if theirs {
                return Ok(());
            }
            io::delete_mover_run(&ctx.client, namespace, name).await
        }
        io::MoverSite::Central(central) => {
            let uid = live.and_then(|s| s.uid()).unwrap_or_default();
            io::delete_central_job(&ctx.client, central, &uid).await
        }
    }
}
