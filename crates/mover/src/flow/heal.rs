//! The ONE stale-id self-heal step every id-consuming path shares.

use kopiur_kopia::ReadSession;
use tracing::{info, warn};

use kopiur_mover::batch_delete::{HealRefusal, anchor_self_heal_allowed};
use kopiur_mover::resolve::match_current_manifest;
use kopiur_mover::workspec::SnapshotAnchor;

use crate::flow::connect::FlowRoute;

/// The ONE stale-id self-heal step every id-consuming path shares (the three
/// restore paths and [`delete_one`]): kopia rewrites a snapshot's manifest id on
/// pin, so a recorded id can name a manifest that no longer exists.
///
/// Re-resolves the CURRENT live manifest id from the anchor (source path +
/// identity + start time) via a fresh `snapshot list`, and returns it only when
/// it differs from `stale`. Otherwise the [`HealRefusal`] says why:
/// [`HealRefusal::NoStartTime`] is the data-safety gate — the anchor has no
/// PARSEABLE `start_time` ([`anchor_self_heal_allowed`]), and a path-only match
/// could be the identity's NEXT backup (a restore would silently write different
/// data, a delete destroy an untargeted snapshot), so it fails closed;
/// [`HealRefusal::NoMatch`] a missing, ambiguous or unchanged match, and
/// [`HealRefusal::ListFailed`] a failed re-resolving list. `op` names the
/// calling path in the structured log line.
pub(crate) async fn live_id_for_heal<R: FlowRoute>(
    client: &ReadSession<R>,
    anchor: &SnapshotAnchor,
    stale: &str,
    op: &'static str,
) -> std::result::Result<String, HealRefusal> {
    if !anchor_self_heal_allowed(anchor) {
        if !anchor.source_path.is_empty() {
            info!(
                stale = %stale,
                op,
                "recorded snapshot has no valid status.timing.startTime, so a changed id is not \
                 re-resolved: a restore of a gone id fails with not-found, and a delete leaves \
                 any current snapshot in place (delete it by its current id)",
            );
        }
        return Err(HealRefusal::NoStartTime);
    }
    let list = client
        .snapshot_list(None)
        .await
        .map_err(|e| HealRefusal::ListFailed(e.to_string()))?;
    let live = match_current_manifest(
        &list,
        &anchor.source_path,
        anchor.start_instant(),
        anchor.identity_filter(),
    )
    .map(|e| e.id.clone())
    .filter(|live| live != stale)
    .ok_or(HealRefusal::no_match(R::VISIBILITY))?;
    warn!(
        stale = %stale,
        live = %live,
        op,
        "recorded snapshot id not found (changed by a pin); using the current id",
    );
    Ok(live)
}
