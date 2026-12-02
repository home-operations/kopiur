//! Origin gating for the `Snapshot` reconciler: the hold for an origin marker
//! this build cannot parse, and the steady-state pins for CATALOG rows
//! (`Discovered`, `Adopted`, `Replicated`) — retention history, never runs.

use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::snapshot::SnapshotPhase;
use kopiur_api::{Origin, Snapshot};

use crate::consts::SNAPSHOT_CLEANUP_FINALIZER;
use crate::error::Result;
use crate::io;

use super::{
    Pass, TERMINAL_SNAPSHOT_STEADY_REQUEUE, needs_terminal_pin, plan, snapshot_ready_status,
};

/// Warn about, and hold, a Snapshot whose origin marker this build cannot parse.
/// Inert on purpose: no finalizer, no phase pin, no Job — just surface it and
/// keep re-checking at the steady cadence in case a newer writer completes it.
pub(super) fn hold_unrecognized_origin(pass: &Pass<'_>) -> Action {
    let (backup, namespace, name) = (pass.backup, pass.namespace.as_str(), pass.name.as_str());
    tracing::warn!(
        backup = %name, namespace = %namespace,
        label = backup.labels().get(crate::consts::ORIGIN_LABEL).map(String::as_str).unwrap_or(""),
        "unrecognized origin label on Snapshot; ignoring it. Fix: correct or remove the \
         kopiur.home-operations.com/origin label, or upgrade kopiur"
    );
    Action::requeue(TERMINAL_SNAPSHOT_STEADY_REQUEUE)
}

/// Exhaustive over `Origin` (ADR §5.5): `Discovered`, `Adopted`, and
/// `Replicated` rows are catalog history, not runs, and are pinned here — the
/// returned `Action` ends the pass. `Scheduled`/`Manual` are the only origins
/// that ever mint a mover Job; they answer `None` and fall through to it.
pub(super) async fn pin_catalog_origin(pass: &Pass<'_>, origin: Origin) -> Result<Option<Action>> {
    let (_, backup, api, _, name) = pass.parts();
    let action = match origin {
        Origin::Discovered => pin_discovered_row(backup, api, name).await?,
        Origin::Adopted => {
            pin_catalog_row(
                backup,
                api,
                name,
                origin,
                "Adopted",
                "existing snapshot adopted by a SnapshotPolicy",
            )
            .await?
        }
        Origin::Replicated => {
            pin_catalog_row(
                backup,
                api,
                name,
                origin,
                "Replicated",
                "copy created by a SnapshotReplication run",
            )
            .await?
        }
        Origin::Scheduled | Origin::Manual => return Ok(None),
    };
    Ok(Some(action))
}

/// `Origin::Discovered` steady-state pin: catalog rows, not runs — never spawn a
/// Job. Pins the `Discovered` phase (with kstatus Ready, ADR-0005 §2) and
/// `status.origin` if unset, then stops. Extracted from the dispatcher's
/// `match origin` (now [`pin_catalog_origin`]; pure refactor of existing
/// behavior — no semantic change) to keep the match legible under the
/// complexity ratchet.
pub(super) async fn pin_discovered_row(
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
) -> Result<Action> {
    if needs_terminal_pin(
        backup.status.as_ref().and_then(|s| s.phase.as_ref()),
        &SnapshotPhase::Discovered,
    ) {
        let mut status = snapshot_ready_status(
            backup,
            SnapshotPhase::Discovered,
            "Discovered",
            "snapshot found in the repository",
        );
        status["origin"] = serde_json::json!(Origin::Discovered.label_value());
        io::patch_status(api, name, status).await?;
    }
    Ok(Action::requeue(TERMINAL_SNAPSHOT_STEADY_REQUEUE))
}

/// Steady-state pin for a CATALOG row that is retention-governed history, never
/// a run: `Origin::Adopted` (a row the catalog scan / auto-adoption re-attached
/// to a live `SnapshotPolicy`) and `Origin::Replicated` (a dest-side copy CR a
/// `SnapshotReplication` run minted for a kopia snapshot it `snapshot migrate`d).
/// Like `Discovered` neither may ever enter the backup-run machinery or mint a
/// mover Job; unlike it both ARE retention-governed, so they pin
/// `phase: Succeeded`, not `Discovered`. Mirrors [`pin_discovered_row`]'s
/// idempotent guard: the status patch (phase + terminal kstatus Ready +
/// `status.origin`) only fires when the phase hasn't already converged.
///
/// Belt-and-braces: such a row is normally stamped with the snapshot-cleanup
/// finalizer by the mutating webhook at admission (its CR deletion cascades to
/// the kopia manifest via the normal batched snapdel path), but this arm returns
/// before `reconcile_inner`'s main `ensure_finalizer` call, so self-heal it here
/// too — a no-op cluster call when the finalizer is already present.
///
/// PROVENANCE GATE ([`plan::adopted_row_has_provenance`]): pin
/// `Succeeded`/terminal-kstatus ONLY for a CONTROLLER/MOVER-WRITTEN row — one
/// whose `status.snapshot` was set by `adopt_one`'s create→status-patch flow or
/// by the replication mover's atomic post-CREATE status body. A user-applied
/// BARE `origin: adopted|replicated` label with no `status.snapshot` resolves
/// the origin (via the label fallback in `resolve_origin`) but must stay
/// PHASE-LESS: a phantom `Succeeded` row would enter `retention_view`
/// (creationTimestamp fallback), claim a GFS bucket, and displace a REAL
/// snapshot into the breaker-exempt retention delete set — and it would set
/// `has_history`, suppressing a recreated policy's on-demand scan. The genuine
/// flows converge within a pass, so an interim row is only transiently
/// phase-less and invisible to retention.
pub(super) async fn pin_catalog_row(
    backup: &Snapshot,
    api: &Api<Snapshot>,
    name: &str,
    origin: Origin,
    reason: &str,
    message: &str,
) -> Result<Action> {
    io::ensure_finalizer(api, backup, SNAPSHOT_CLEANUP_FINALIZER).await?;
    if plan::adopted_row_has_provenance(backup)
        && needs_terminal_pin(
            backup.status.as_ref().and_then(|s| s.phase.as_ref()),
            &SnapshotPhase::Succeeded,
        )
    {
        let mut status = snapshot_ready_status(backup, SnapshotPhase::Succeeded, reason, message);
        status["origin"] = serde_json::json!(origin.label_value());
        io::patch_status(api, name, status).await?;
    }
    Ok(Action::requeue(TERMINAL_SNAPSHOT_STEADY_REQUEUE))
}
