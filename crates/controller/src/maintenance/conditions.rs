//! Transition-guarded status-condition writes (G6): `LeaseOwned`, `Ready`, and
//! the #871 `LastRunSucceeded` run-outcome condition.

use crate::error::Result;
use crate::io;
use kopiur_api::Maintenance;
use kube::Api;

/// Patch the single `LeaseOwned` condition only when its status/reason actually
/// changes, so the controller does not hot-loop on its own status writes (G6).
/// Returns whether it wrote — the transition gate for a one-shot Event.
///
/// Never the first condition writer of its pass ([`set_ready_if_changed`] runs
/// before every call but the held-repository one), so the array it upserts into
/// is the LIVE one ([`io::live_conditions`]): built from the reconcile-start
/// snapshot, the merge patch would restore the `Ready`/`Reconciling`/`Stalled`
/// that `set_ready_if_changed` wrote moments earlier. `observedGeneration` stays
/// the generation this pass observed.
pub(super) async fn patch_condition_if_changed(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
    status: &str,
    reason: &str,
    message: &str,
) -> Result<bool> {
    // Cheap pre-check on the snapshot: no GET when nothing changes (G6).
    let snapshot = maint.status.as_ref().map(|s| s.conditions.as_slice());
    if lease_owned_conditions(snapshot.unwrap_or_default(), 0, status, reason, message).is_none() {
        return Ok(false);
    }
    let observed_gen = maint.metadata.generation.unwrap_or(0);
    let live = io::live_conditions(api, name, maint).await;
    let Some(conditions) = lease_owned_conditions(&live, observed_gen, status, reason, message)
    else {
        return Ok(false);
    };
    let body = serde_json::json!({ "observedGeneration": observed_gen, "conditions": conditions });
    io::patch_status(api, name, body).await?;
    Ok(true)
}

/// **Pure.** The FULL `conditions` array with `LeaseOwned` upserted onto
/// `existing`, or `None` when its status and reason are already current (G6).
/// The whole array, not a one-element one: [`io::patch_status`] is a JSON merge
/// patch, which replaces an array wholesale, so a lone `LeaseOwned` entry used to
/// erase the `Ready`/`Reconciling`/`Stalled` conditions [`set_ready_if_changed`]
/// writes. The upsert keeps `lastTransitionTime` while the status is unchanged.
pub(super) fn lease_owned_conditions(
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    observed_gen: i64,
    status: &str,
    reason: &str,
    message: &str,
) -> Option<Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>> {
    use kopiur_api::maintenance::LEASE_OWNED_CONDITION;
    let unchanged = existing
        .iter()
        .find(|c| c.type_ == LEASE_OWNED_CONDITION)
        .is_some_and(|c| c.status == status && c.reason == reason);
    if unchanged {
        return None;
    }
    let conditions = io::upsert_condition_status(
        existing,
        LEASE_OWNED_CONDITION,
        status,
        reason,
        message,
        Some(observed_gen),
    );
    Some(conditions)
}

/// **Pure.** The FULL `conditions` array with the kstatus `Ready` set
/// (ADR-0005 §2) and `LastRunSucceeded` (#871) folded onto the status's
/// current conditions, or `None` when that is exactly what is already there
/// (G6: no hot-loop on our own status writes — `upsert` keeps every unchanged
/// condition's `lastTransitionTime`, so an unchanged fold compares equal).
///
/// Precedence, first match wins:
/// 1. a mover-recorded lease block (`LeaseOwned=False` with a lease-holder
///    reason) — runs are *yielding*: kopia's recorded maintenance owner is a
///    foreign identity and the takeover policy forbids claiming it. GC and
///    compaction are NOT happening and waiting cannot fix it, so `Stalled`
///    with the remediation instead of a misleading `Ready=True`. Other
///    `LeaseOwned=False` reasons (WaitingForRepository, MaintenanceFailed)
///    keep their own flows;
/// 2. `spec.readiness.mode: RunOutcome` with a failure streak at/above
///    `failureThreshold` — `Stalled`/`LastRunFailed` (the shared
///    [`crate::run_outcome::fold_readiness`]; Maintenance has no manual-trigger
///    token, so the trigger gate is always clear);
/// 3. otherwise `Ready`/`Reconciled`.
///
/// `LastRunSucceeded` is written in every case, whatever the mode — `Unknown`/
/// [`MAINTENANCE_YIELDING_REASON`] while runs yield (case 1).
pub(super) fn maintenance_ready_conditions(
    maint: &Maintenance,
) -> Option<Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>> {
    use crate::run_outcome::{TriggerGate, fold_readiness, last_run_condition};
    let status = maint.status.as_ref();
    let existing: Vec<_> = status.map(|s| s.conditions.clone()).unwrap_or_default();
    let health = super::maintenance_run_health(status);
    let lease_blocked = lease_yield(&existing);
    let (outcome, reason, message) = match &lease_blocked {
        Some(holder) => (
            io::ReadyOutcome::Stalled,
            MAINTENANCE_YIELDING_REASON,
            format!(
                "maintenance is not running because another owner holds it ({holder}). Fix: \
                 set spec.ownership.takeoverPolicy=Force once to take ownership, then revert it"
            ),
        ),
        None => {
            let readiness = kopiur_api::common::effective_readiness(maint.spec.readiness.as_ref());
            match fold_readiness(
                readiness.mode,
                readiness.failure_threshold,
                &health,
                &TriggerGate::Clear,
            ) {
                Some(over) => (over.outcome, over.reason, over.message),
                None => (
                    io::ReadyOutcome::Ready,
                    "Reconciled",
                    "maintenance is reconciled".to_string(),
                ),
            }
        }
    };
    let observed_gen = Some(maint.metadata.generation.unwrap_or(0));
    let conditions = io::set_ready(&existing, observed_gen, outcome, reason, &message);
    let conditions = match &lease_blocked {
        // A yielding run did no GC/compaction, so it is neither a success nor
        // a failure: report Unknown rather than a stale True/False verdict.
        Some(holder) => io::upsert_condition_status(
            &conditions,
            kopiur_api::consts::LAST_RUN_SUCCEEDED_CONDITION,
            "Unknown",
            MAINTENANCE_YIELDING_REASON,
            &format!(
                "Maintenance runs are yielding: another owner holds the kopia maintenance \
                 lease ({holder}), so runs complete without doing any GC or compaction and \
                 their outcome says nothing about repository health. Fix: set \
                 spec.ownership.takeoverPolicy=Force once to take ownership, then revert it; \
                 the next real run reports its outcome here."
            ),
            observed_gen,
        ),
        None => last_run_condition(&conditions, observed_gen, &health),
    };
    (conditions != existing).then_some(conditions)
}

/// `reason` for `Ready`=`False`/`Stalled` AND `LastRunSucceeded`=`Unknown`
/// while maintenance runs yield the lease to a foreign owner.
pub(super) const MAINTENANCE_YIELDING_REASON: &str = "MaintenanceYielding";

/// **Pure.** The lease holder's message when the mover recorded a lease
/// block (`LeaseOwned=False` with a lease-holder reason): runs are *yielding*
/// and do no GC/compaction. `None` otherwise — other `LeaseOwned=False`
/// reasons (WaitingForRepository, MaintenanceFailed) are not yields.
pub(super) fn lease_yield(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<String> {
    conditions
        .iter()
        .find(|c| {
            c.type_ == kopiur_api::maintenance::LEASE_OWNED_CONDITION
                && c.status == "False"
                && (c.reason == kopiur_api::maintenance::LEASE_HELD_BY_OTHER_REASON
                    || c.reason == kopiur_api::maintenance::LEASE_TAKEOVER_PROMPT_REASON)
        })
        .map(|c| c.message.clone())
}

/// Whether the run that just finished YIELDED the lease, read from the LIVE
/// conditions: the mover writes `LeaseOwned` before its Job completes, so the
/// reconcile-start snapshot may predate it.
pub(super) async fn run_yielded(api: &Api<Maintenance>, name: &str, maint: &Maintenance) -> bool {
    lease_yield(&io::live_conditions(api, name, maint).await).is_some()
}

/// Write [`maintenance_ready_conditions`] for a `Maintenance` that has reached a
/// healthy reconciled state (its repository accepts maintenance — Ready, or
/// Degraded-but-curable per the #413 gate), only when it changes (G6).
/// Preserves the mover-owned `LeaseOwned` condition via the upsert.
pub(super) async fn set_ready_if_changed(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
) -> Result<()> {
    let Some(conditions) = maintenance_ready_conditions(maint) else {
        return Ok(());
    };
    let observed_gen = maint.metadata.generation.unwrap_or(0);
    io::patch_status(
        api,
        name,
        serde_json::json!({
            "observedGeneration": observed_gen,
            "conditions": conditions,
        }),
    )
    .await
}

/// Say on `Ready` that the repository is behind a kopia server, whose
/// maintenance this object can never run. Stalled: only an edit clears it.
pub(super) async fn report_server_repository(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
    why: &str,
) -> Result<()> {
    let existing = maint.status.as_ref().map(|s| s.conditions.as_slice());
    let generation = maint.metadata.generation;
    let conditions = io::set_ready(
        existing.unwrap_or_default(),
        generation,
        io::ReadyOutcome::Stalled,
        crate::consts::KOPIA_SERVER_REFUSED_REASON,
        why,
    );
    io::patch_status_if_changed(
        api,
        name,
        serde_json::to_value(&maint.status).ok().as_ref(),
        serde_json::json!({ "observedGeneration": generation, "conditions": conditions }),
    )
    .await?;
    Ok(())
}

/// Re-run [`set_ready_if_changed`] right AFTER this pass recorded a run outcome,
/// so `LastRunSucceeded` (and, under `readiness.mode: RunOutcome`, `Ready`)
/// reflect it now instead of on the next reconcile. The base is the LIVE
/// status, re-read whole (this is never the first status writer of its pass,
/// and a merge patch REPLACES the conditions array, so a stale base would undo
/// the earlier write); `update` then re-applies what this pass just patched, in
/// case the re-read raced it.
pub(super) async fn refresh_ready_after_outcome(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
    update: impl FnOnce(&mut kopiur_api::MaintenanceStatus),
) -> Result<()> {
    // The WHOLE live status, not just its conditions: the readiness fold reads
    // the run blocks and `manualRun` too, and another writer (the mover's
    // lease/ownership patch, an earlier write this pass) may have moved them
    // since `maint` was observed. `metadata` (so `observedGeneration`) stays the
    // observed object's — see `io::live_conditions`.
    let live = io::live_conditions_source(api, name, maint).await;
    let mut next = maint.clone();
    if let Some(live) = live {
        next.status = live.status;
    }
    update(next.status.get_or_insert_with(Default::default));
    set_ready_if_changed(api, name, &next).await
}
