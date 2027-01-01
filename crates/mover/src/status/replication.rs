//! `{ "status": ... }` merge bodies and `Ready` messages for repository and
//! snapshot replication terminal PATCHes, plus the per-run counters they report.
//! Pure. Each body's one-element `conditions` array is upserted into the target's
//! LIVE conditions by the reporter (`patch_raw` → `conditions_merge`), never sent
//! as a replacement array (#871).

use serde::{Deserialize, Serialize};

/// `{ "status": ... }` body for a successful replication: stamp `lastReplicated`,
/// the destination backend, phase `Succeeded`, and a `Ready=True` condition.
pub fn replicate_ok_body(dest: &str, now: &chrono::DateTime<chrono::Utc>) -> serde_json::Value {
    let ts = now.to_rfc3339();
    serde_json::json!({
        "status": {
            "phase": "Succeeded",
            "destinationBackend": dest,
            "lastReplicated": ts,
            "conditions": [{
                "type": "Ready",
                "status": "True",
                "reason": "ReplicationSucceeded",
                "message": format!("replicated to {dest}"),
                "lastTransitionTime": ts,
                "observedGeneration": 0,
            }],
        }
    })
}

/// `{ "status": ... }` body for a failed replication: phase `Failed` + a
/// `Ready=False` condition.
pub fn replicate_failed_body(message: &str) -> serde_json::Value {
    serde_json::json!({
        "status": {
            "phase": "Failed",
            "conditions": [{
                "type": "Ready",
                "status": "False",
                "reason": "ReplicationFailed",
                "message": message,
                "lastTransitionTime": chrono::Utc::now().to_rfc3339(),
                "observedGeneration": 0,
            }],
        }
    })
}

/// The per-run counters a snapshot-replication terminal PATCH reports
/// (`SnapshotReplication.status.lastRun`). Field names are pinned by the
/// serde attrs to the CRD's camelCase wire shape — a drifting name is
/// silently pruned by the apiserver.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotReplicationRunStats {
    /// How many distinct source identities the selection matched.
    pub identities_selected: usize,
    /// How many snapshots newly arrived on the destination this run.
    pub snapshots_copied: usize,
    /// How many expected snapshots were already on the destination.
    pub already_present: usize,
    /// How many expected snapshots did NOT arrive (post-verify misses).
    pub failed: usize,
    /// How many dest-side copy CRs this run's pruning deleted.
    pub pruned: usize,
    /// How many copy CRs were removed because their snapshot is gone from the
    /// destination (issue #935).
    pub stale_copies_removed: usize,
    /// How many copies lack files kopia could not read from the source.
    pub damaged_copies: usize,
    /// How many INCOMPLETE source manifests (checkpoints an interrupted
    /// `kopia snapshot create` left behind) of selected identities this run
    /// deliberately did not replicate (issue #477).
    pub incomplete_skipped: usize,
}

/// The `Ready=True` message for a successful snapshot replication. Skipped
/// incomplete source manifests are named here (not only in the mover log) so
/// `kubectl describe` shows an abandoned checkpoint worth cleaning up (#477).
pub fn snapshot_replicate_success_message(stats: &SnapshotReplicationRunStats) -> String {
    let mut msg = format!(
        "replicated {} snapshot(s) across {} identit{} ({} already present, {} pruned)",
        stats.snapshots_copied,
        stats.identities_selected,
        if stats.identities_selected == 1 {
            "y"
        } else {
            "ies"
        },
        stats.already_present,
        stats.pruned,
    );
    push_copy_problems(&mut msg, stats);
    push_incomplete_skipped(&mut msg, stats);
    msg
}

/// The `Ready=True` message when no source identity matched the selection.
/// Still names skipped incomplete manifests: a source holding ONLY checkpoints
/// (an interrupted first backup) selects nothing, and saying just "nothing to
/// replicate" would hide the abandoned upload (#477).
pub fn snapshot_replicate_no_match_message(stats: &SnapshotReplicationRunStats) -> String {
    let mut msg = "no source identities matched the selection; nothing to replicate".to_string();
    push_copy_problems(&mut msg, stats);
    push_incomplete_skipped(&mut msg, stats);
    msg
}

/// Copies that were lost or lack files. Said on failed runs too: neither has to do
/// with why the run failed.
fn push_copy_problems(msg: &mut String, stats: &SnapshotReplicationRunStats) {
    if stats.stale_copies_removed > 0 {
        msg.push_str(&format!(
            "; removed {} copy Snapshot(s) whose kopia snapshot was deleted by something other \
             than Kopiur (names in the mover log)",
            stats.stale_copies_removed
        ));
    }
    if stats.damaged_copies > 0 {
        msg.push_str(&format!(
            "; {} cop{} missing files that kopia could not read from the source (names in the \
             mover log)",
            stats.damaged_copies,
            if stats.damaged_copies == 1 {
                "y is"
            } else {
                "ies are"
            },
        ));
    }
}

fn push_incomplete_skipped(msg: &mut String, stats: &SnapshotReplicationRunStats) {
    if stats.incomplete_skipped > 0 {
        msg.push_str(&format!(
            "; skipped {} incomplete source snapshot(s) left by interrupted backups (ids in \
             the mover log)",
            stats.incomplete_skipped
        ));
    }
}

/// `{ "status": ... }` body for a successful snapshot replication: phase
/// `Succeeded`, `lastReplicated`, the `lastRun` counters, and a `Ready=True`
/// condition. `reason`/`message` are caller-supplied so the zero-match run
/// (`NoIdentitiesMatched`) reads differently from a real copy wave.
/// `observedGeneration` is 0 — the controller heals it (and Ready) on its next
/// pass; the mover never knows the CR's generation (two-pass contract).
pub fn snapshot_replicate_ok_body(
    dest: &str,
    now: &chrono::DateTime<chrono::Utc>,
    stats: &SnapshotReplicationRunStats,
    reason: &str,
    message: &str,
) -> serde_json::Value {
    let ts = now.to_rfc3339();
    serde_json::json!({
        "status": {
            "phase": "Succeeded",
            "lastReplicated": ts,
            "lastRun": stats,
            "conditions": [{
                "type": "Ready",
                "status": "True",
                "reason": reason,
                "message": format!("{message} (destination: {dest})"),
                "lastTransitionTime": ts,
                "observedGeneration": 0,
            }],
        }
    })
}

/// `{ "status": ... }` body for a failed snapshot replication: phase `Failed`
/// and a `Ready=False`/`ReplicationFailed` condition carrying the actionable
/// message. Carries `lastRun` counters when the run got far enough to have
/// them (post-verify misses land here with `failed` set).
pub fn snapshot_replicate_failed_body(
    message: &str,
    stats: Option<&SnapshotReplicationRunStats>,
) -> serde_json::Value {
    let mut message = message.to_string();
    if let Some(stats) = stats {
        push_copy_problems(&mut message, stats);
    }
    let mut status = serde_json::json!({
        "phase": "Failed",
        "conditions": [{
            "type": "Ready",
            "status": "False",
            "reason": "ReplicationFailed",
            "message": message,
            "lastTransitionTime": chrono::Utc::now().to_rfc3339(),
            "observedGeneration": 0,
        }],
    });
    if let Some(s) = stats {
        status["lastRun"] = serde_json::to_value(s).expect("stats serialize");
    }
    serde_json::json!({ "status": status })
}
