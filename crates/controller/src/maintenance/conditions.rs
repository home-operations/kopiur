//! Transition-guarded status-condition writes (G6): `LeaseOwned` and `Ready`.

use crate::error::Result;
use crate::io;
use kopiur_api::Maintenance;
use kube::Api;

/// Patch the single `LeaseOwned` condition only when its status/reason actually
/// changes, so the controller does not hot-loop on its own status writes (G6).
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
) -> Result<()> {
    // Cheap pre-check on the snapshot: no GET when nothing changes (G6).
    let snapshot = maint.status.as_ref().map(|s| s.conditions.as_slice());
    if lease_owned_conditions(snapshot.unwrap_or_default(), 0, status, reason, message).is_none() {
        return Ok(());
    }
    let observed_gen = maint.metadata.generation.unwrap_or(0);
    let live = io::live_conditions(api, name, maint).await;
    let Some(conditions) = lease_owned_conditions(&live, observed_gen, status, reason, message)
    else {
        return Ok(());
    };
    let body = serde_json::json!({ "observedGeneration": observed_gen, "conditions": conditions });
    io::patch_status(api, name, body).await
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

/// Upsert the kstatus `Ready` conditions (ADR-0005 §2) for a `Maintenance` that has
/// reached a healthy reconciled state (its repository accepts maintenance — Ready,
/// or Degraded-but-curable per the #413 gate), but only when the `Ready` condition
/// actually changes — so the controller does not hot-loop on its own status writes
/// (G6). Preserves the mover-owned `LeaseOwned` condition via [`io::set_ready`]'s
/// upsert.
pub(super) async fn set_ready_if_changed(
    api: &Api<Maintenance>,
    name: &str,
    maint: &Maintenance,
) -> Result<()> {
    let existing: Vec<_> = maint
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    // A mover-recorded lease block (`LeaseOwned=False` with a lease-holder
    // reason) means runs are *yielding*: kopia's recorded maintenance owner is a
    // foreign identity and the takeover policy forbids claiming it. Repository
    // GC/compaction is NOT happening and waiting cannot fix it, so surface
    // Stalled (kstatus, ADR-0005 §2) with the remediation instead of a
    // misleading Ready=True. Other `LeaseOwned=False` reasons (e.g.
    // WaitingForRepository, MaintenanceFailed) keep their own flows.
    let lease_blocked = existing
        .iter()
        .find(|c| {
            c.type_ == kopiur_api::maintenance::LEASE_OWNED_CONDITION
                && c.status == "False"
                && (c.reason == kopiur_api::maintenance::LEASE_HELD_BY_OTHER_REASON
                    || c.reason == kopiur_api::maintenance::LEASE_TAKEOVER_PROMPT_REASON)
        })
        .map(|c| c.message.clone());
    let (outcome, reason, message) = match &lease_blocked {
        Some(holder) => (
            io::ReadyOutcome::Stalled,
            "MaintenanceYielding",
            format!(
                "maintenance is not running because another owner holds it ({holder}). Fix: \
                 set spec.ownership.takeoverPolicy=Force once to take ownership, then revert it"
            ),
        ),
        None => (
            io::ReadyOutcome::Ready,
            "Reconciled",
            "maintenance is reconciled".to_string(),
        ),
    };
    // Transition guard (G6): only write when Ready does not already reflect
    // this outcome + reason.
    if io::ready_unchanged(&existing, outcome, reason) {
        return Ok(());
    }
    let observed_gen = maint.metadata.generation.unwrap_or(0);
    let conditions = io::set_ready(&existing, Some(observed_gen), outcome, reason, &message);
    io::patch_status(
        api,
        name,
        serde_json::json!({
            "observedGeneration": observed_gen,
            "conditions": conditions,
        }),
    )
    .await?;
    Ok(())
}
