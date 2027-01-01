//! Snapshot pin reconciliation: (un)pin, then re-resolve the rewritten
//! manifest id for `status.snapshot`.

use kopiur_api::snapshot::SnapshotInfo;
use kopiur_kopia::{ReadSession, Route, WriteSession};
use tracing::warn;

use kopiur_mover::error::{KopiaOp, Result};
use kopiur_mover::resolve::{match_current_manifest, resolved_identity_of};
use kopiur_mover::status::StatusUpdate;
use kopiur_mover::workspec::{KOPIUR_PIN_NAME, MoverWorkSpec, SnapshotPinOp};

use crate::flow::kopia;

/// The [`Operation::SnapshotPin`] arm of `run_operation`.
pub(crate) async fn run_pin<R: Route>(
    client: &WriteSession<R>,
    spec: &MoverWorkSpec,
    op: &SnapshotPinOp,
) -> Result<StatusUpdate> {
    // Reconcile kopia's pin state with Snapshot.spec.pin (ADR-0005 §13(c))
    // so kopia's own maintenance/expire honors the pin on object stores.
    // Idempotent: kopia treats a redundant add/remove as a no-op.
    //
    // kopia's pin/unpin REWRITES the manifest id (`UpdateSnapshot` saves a
    // new manifest, deletes the old), so after the op we re-resolve the
    // CURRENT id and report it back — otherwise status.snapshot.kopiaSnapshotID
    // is left pointing at a deleted manifest (breaking snapshotRef restore
    // and the finalizer delete). The start-time anchor is captured BEFORE
    // the pin when the work spec didn't carry one, since the old id is gone
    // afterward.
    let anchor_start = pin_start_anchor(client, op).await;
    if op.pin {
        client
            .snapshot_pin(&op.snapshot_id, KOPIUR_PIN_NAME)
            .await
            .map_err(kopia(KopiaOp::SnapshotPin))?;
    } else {
        client
            .snapshot_unpin(&op.snapshot_id, KOPIUR_PIN_NAME)
            .await
            .map_err(kopia(KopiaOp::SnapshotPin))?;
    }
    match resolve_pinned_info(client, op, &spec.identity.source_path, anchor_start).await {
        Some(info) => Ok(StatusUpdate::succeeded_pin(info, chrono::Utc::now())),
        // Re-resolution was inconclusive (ambiguous match / list failed).
        // The (un)pin itself SUCCEEDED, so never regress to a failure —
        // just leave status.snapshot untouched and say so, in the status too: a
        // delete by the old id would find nothing.
        None => {
            warn!(
                snapshot_id = %op.snapshot_id,
                "snapshot (un)pin succeeded but the new snapshot id could not be \
                 looked up; status.snapshot.kopiaSnapshotID may be stale until the next \
                 pin",
            );
            Ok(StatusUpdate::succeeded_pin_unresolved(
                &op.snapshot_id,
                chrono::Utc::now(),
            ))
        }
    }
}

/// Capture the start-time anchor for a pin op BEFORE the (un)pin runs. The work
/// spec normally carries it (`status.timing.startTime`); when it doesn't (older
/// CRs), look it up from the still-present pre-pin manifest id, since the id is
/// deleted once the pin rewrites the manifest.
async fn pin_start_anchor<R: Route>(
    client: &ReadSession<R>,
    op: &SnapshotPinOp,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Some(t) = op.anchor.start_instant() {
        return Some(t);
    }
    let list = client.snapshot_list(None).await.ok()?;
    list.iter()
        .find(|e| e.id == op.snapshot_id)
        .map(|e| e.start_time)
}

/// After a pin/unpin, re-resolve the snapshot's CURRENT manifest id (kopia
/// rewrote it) into a `SnapshotInfo` for `status.snapshot`. Matches on the
/// snapshot's stable source path (anchor, else the resolved identity) plus the
/// pre-pin start-time anchor, narrowed by `op.anchor.identity_filter()`
/// (`username`/`hostname`) when the anchor carries one — required so a shared
/// repository never cross-matches another namespace's or cluster's snapshot
/// that happens to share the exact same source path (see
/// `kopiur_mover::resolve::match_current_manifest`). `None` when unresolvable
/// or ambiguous.
async fn resolve_pinned_info<R: Route>(
    client: &ReadSession<R>,
    op: &SnapshotPinOp,
    fallback_source_path: &str,
    start: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<SnapshotInfo> {
    let source_path = if op.anchor.source_path.is_empty() {
        fallback_source_path.to_string()
    } else {
        op.anchor.source_path.clone()
    };
    let list = client.snapshot_list(None).await.ok()?;
    let entry = match_current_manifest(&list, &source_path, start, op.anchor.identity_filter())?;
    Some(SnapshotInfo {
        kopia_snapshot_id: entry.id.clone(),
        identity: resolved_identity_of(&entry.source),
        // The pin restamp deliberately touches only id + identity; an absent
        // description is elided from the Merge PATCH, so the create-time value
        // (if any) is left untouched.
        description: None,
    })
}
