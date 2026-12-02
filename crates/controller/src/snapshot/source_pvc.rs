//! Missing-source-PVC bounded outcome (#382 M5).
//!
//! A Snapshot whose DIRECT source PVC was deleted used to map to
//! `Error::MissingDependency` (Transient) inside the colocation helper and
//! retry every 30-60s forever. It now parks behind the registered
//! `SourcePvcAvailable=False` structural gate (stable status bytes, a
//! transition-gated Warning Event, the slow 300s cadence) and flips to terminal
//! `Failed` once the deadline — anchored on the gate condition's
//! `lastTransitionTime`, which `upsert_condition` stamps ONCE and preserves
//! while status+message stay unchanged (the `preflightSince` pattern without a
//! new status field) — expires. Every decision below is a pure fn over
//! condition fixtures.

use kube::runtime::controller::Action;
use kube::{Api, Resource};

use kopiur_api::Snapshot;
use kopiur_api::snapshot::SnapshotPhase;

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

use super::{backup_policy, existing_conditions, snapshot_ready_status_with_condition_on};

/// The gate/Event message for a missing DIRECT source PVC. Contains ONLY the
/// PVC identity — no timestamps or attempt counters: volatile status bytes
/// re-trigger the primary watch and hot-loop the reconciler.
pub(crate) fn source_pvc_missing_message(pvc_ns: &str, pvc_name: &str) -> String {
    format!(
        "source PVC `{pvc_ns}/{pvc_name}` does not exist; the backup waits, then fails at the \
         missing-source deadline. Fix: recreate the PVC, or point the SnapshotPolicy's \
         spec.sources at an existing PVC"
    )
}

/// The transient message when the OPERATOR-STAGED claim (copyMethod
/// Snapshot/Clone) vanished mid-launch: a restage race, not a user error —
/// deliberately never "recreate your PVC".
pub(super) fn staged_claim_missing_message(pvc_ns: &str, claim: &str) -> String {
    format!(
        "staged source PVC `{pvc_ns}/{claim}` disappeared before the mover started; \
         restaging automatically"
    )
}

/// Map an absent colocation claim to its per-caller error (the M5 mapping
/// table): the operator-staged claim is a transient restage race
/// ([`Error::MissingDependency`]); the DIRECT source PVC is the structural
/// parked outcome ([`Error::MissingSourcePvc`]).
pub(crate) fn absent_claim_error(staged: bool, pvc_ns: &str, pvc_name: &str) -> Error {
    if staged {
        Error::MissingDependency(staged_claim_missing_message(pvc_ns, pvc_name))
    } else {
        Error::MissingSourcePvc(source_pvc_missing_message(pvc_ns, pvc_name))
    }
}

/// Whether the `SourcePvcAvailable` gate is currently at its blocked polarity
/// (`False`) in `conditions` — the single polarity read the transition-gating
/// and clear decisions below both derive from.
pub(super) fn source_pvc_gate_is_false(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    conditions
        .iter()
        .any(|c| c.type_ == crate::consts::SOURCE_PVC_AVAILABLE_CONDITION && c.status == "False")
}

/// The deadline ANCHOR: the `SourcePvcAvailable=False` condition's
/// `lastTransitionTime` (RFC 3339), stamped once by the first parking write and
/// preserved by `upsert_condition` while the park persists. `None` when the
/// gate is absent or cleared (`True`) — no anchor, no expiry.
pub(crate) fn source_pvc_missing_since(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<String> {
    conditions
        .iter()
        .find(|c| c.type_ == crate::consts::SOURCE_PVC_AVAILABLE_CONDITION && c.status == "False")
        .map(|c| c.last_transition_time.0.to_string())
}

/// PURE deadline→Failed decision: has the parked-since anchor been missing
/// longer than the configured deadline? `None` deadline (the `0` escape hatch)
/// or no/unparseable anchor → never expired (fail-safe: no spurious terminal
/// `Failed`). Mirrors [`plan::preflight_expired`]'s `>=` boundary.
pub(crate) fn source_pvc_deadline_expired(
    since: Option<&str>,
    deadline: Option<std::time::Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let (Some(d), Some(since)) = (
        deadline,
        since.and_then(kopiur_api::common::parse_rfc3339_utc),
    ) else {
        return false;
    };
    let elapsed = now - since;
    elapsed >= chrono::Duration::from_std(d).unwrap_or(chrono::Duration::MAX)
}

/// Transition gate for the Warning Event: publish ONLY when the gate is not
/// already `False` (first sighting, or a recover-then-vanish re-transition) —
/// a steady-state park must not republish every 300s pass.
pub(crate) fn should_publish_source_pvc_missing_event(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    !source_pvc_gate_is_false(conditions)
}

/// Whether a successful colocation resolution must flip the gate `True`: ONLY
/// when the condition currently sits at `False`. Absent (the healthy wire — the
/// condition never grows on Snapshots that never hit the gate) or already
/// `True` (cleared) → no write, byte-identical status.
pub(crate) fn source_pvc_gate_clear_needed(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    source_pvc_gate_is_false(conditions)
}

/// Clear the `SourcePvcAvailable` gate (upsert `True`) after a successful
/// colocation resolution — a no-op unless a previous launch attempt parked this
/// Snapshot on the gate ([`source_pvc_gate_clear_needed`]).
pub(super) async fn clear_source_pvc_gate_if_parked(
    api: &Api<Snapshot>,
    backup: &Snapshot,
    name: &str,
    pvc_ns: &str,
    pvc_name: &str,
) -> Result<()> {
    // Cheap pre-check on the reconcile-start copy FIRST: the overwhelming majority of runs
    // never touched this gate, and they must not pay a live GET to learn that.
    if !source_pvc_gate_clear_needed(&existing_conditions(backup)) {
        return Ok(());
    }
    // A run that DID park reaches here after the #464 inherit heal (and the
    // `CredentialsAvailable` clear) wrote to the same array, which this patch REPLACES — so
    // re-read live and re-check against THAT, the `fold_slot_heal` discipline.
    let existing = io::live_conditions(api, name, backup).await;
    if !source_pvc_gate_clear_needed(&existing) {
        return Ok(());
    }
    let conditions = io::upsert_condition(
        &existing,
        crate::consts::SOURCE_PVC_AVAILABLE_CONDITION,
        true,
        crate::consts::SOURCE_PVC_FOUND_REASON,
        &format!("source PVC `{pvc_ns}/{pvc_name}` found; the backup can launch"),
        backup.meta().generation,
    );
    io::patch_status(api, name, serde_json::json!({ "conditions": conditions })).await?;
    Ok(())
}

/// The DIRECT source PVC does not exist: fold the `SourcePvcAvailable=False`
/// gate into the park (`Pending`) or — once [`source_pvc_deadline_expired`] —
/// terminal `Failed` status write, publish the transition-gated Warning Event,
/// and hold on the structural cadence via [`Error::MissingSourcePvc`].
///
/// Terminal safety mirrors the preflight-timeout arm: the `Failed` write
/// carries `Stalled=True` (so `TerminalFailed` never re-counts it), the
/// completion metric increments only on the real transition (`wrote`), and the
/// Failed-no-artifact finalizer path (`execute_delete_snapshot`: no
/// `status.snapshot` → release the finalizer, nothing to delete) already
/// handles the row's eventual pruning.
pub(super) async fn handle_missing_source_pvc(
    ctx: &Context,
    api: &Api<Snapshot>,
    backup: &Snapshot,
    name: &str,
    namespace: &str,
    pvc_ns: &str,
    pvc_name: &str,
) -> Result<Action> {
    let msg = source_pvc_missing_message(pvc_ns, pvc_name);
    // LIVE base: this park runs after the #464 inherit heal in the same pass, and the
    // reconcile-start copy would resurrect the hold onto a run whose REAL block is the
    // missing PVC. It also makes the two derivations below read the freshest array — the
    // deadline anchor and the Event transition both live IN the condition, so a start-of-pass
    // copy that predates this pass's own stamp would re-anchor the deadline and re-Event.
    let existing = io::live_conditions(api, name, backup).await;
    let newly_missing = should_publish_source_pvc_missing_event(&existing);
    // Anchor BEFORE this pass's write: a first sighting has no anchor (this
    // write stamps it), so it can never expire on the same pass it was seen.
    let since = source_pvc_missing_since(&existing);
    let expired = source_pvc_deadline_expired(
        since.as_deref(),
        ctx.source_pvc_deadline,
        chrono::Utc::now(),
    );
    let phase = if expired {
        SnapshotPhase::Failed
    } else {
        SnapshotPhase::Pending
    };
    let status = snapshot_ready_status_with_condition_on(
        backup,
        &existing,
        phase,
        crate::consts::SOURCE_PVC_MISSING_REASON,
        &msg,
        crate::consts::SOURCE_PVC_AVAILABLE_CONDITION,
        false,
    );
    let current = serde_json::to_value(&backup.status).ok();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), status).await?;
    if newly_missing {
        io::publish_warning_event(
            ctx,
            backup,
            crate::consts::SOURCE_PVC_MISSING_REASON,
            crate::consts::RECREATE_SOURCE_PVC_ACTION,
            &msg,
        )
        .await;
    }
    if expired {
        if wrote {
            ctx.metrics
                .inc_snapshot_completed("failed", namespace, backup_policy(backup));
        }
        return Ok(Action::await_change());
    }
    Err(absent_claim_error(false, pvc_ns, pvc_name))
}
