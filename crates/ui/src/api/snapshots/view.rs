//! Projecting a `Snapshot` CR into its table row and detail view: stats,
//! failure, lineage and browsability.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use kopiur_api::gates::GateScope;
use kopiur_api::snapshot::repository_ref_for;
use kopiur_api::{Snapshot, SnapshotPhase, SnapshotPolicy};
use kopiur_ops::snapshots::{LoginRepositories, policy_of};
use kopiur_ui_model::views::{
    FailureView, Lineage, SnapshotDetail, SnapshotRefView, SnapshotRow, SnapshotStatsView,
};

use crate::api::{conditions_view, gate_hits, origin_view, repo_ref_display, snapshot_phase_view};
use crate::auth::redact::redact_text;

use super::view_retention_preview;

/// **Pure.** One snapshot as a table row. `logins` are the repositories that record
/// it under a shared login, of those `kopiur_ops::snapshots::repositories_to_check`
/// asked for.
pub fn view_row(snap: &Snapshot, logins: &LoginRepositories) -> SnapshotRow {
    let status = snap.status.as_ref();
    let info = status.and_then(|s| s.snapshot.as_ref());
    let timing = status.and_then(|s| s.timing.as_ref());
    let stats = status.and_then(|s| s.stats.as_ref());
    let namespace = snap.metadata.namespace.clone().unwrap_or_default();
    let repository = repository_ref_for(snap);
    let shown = info.map(|i| logins.show(repository.as_ref(), &namespace, &i.identity));
    SnapshotRow {
        name: snap.metadata.name.clone().unwrap_or_default(),
        phase: status
            .and_then(|s| s.phase.as_ref())
            .map(snapshot_phase_view),
        origin: status.and_then(|s| s.origin).map(origin_view),
        // A NAME or nothing: the SPA uses this as an object reference (a link
        // to the policy, a filter value, a chart series key). A row that
        // carries only a hashed label (#887) names no policy the console
        // could resolve, so it shows none rather than a hash dressed as one.
        policy: policy_of(snap).and_then(|p| p.name()).map(str::to_string),
        repository: repository.map(|r| repo_ref_display(&r, Some(&namespace))),
        kopia_snapshot_id: info.map(|i| i.kopia_snapshot_id.clone()),
        identity: shown.as_ref().map(|s| s.identity.clone()),
        recorded_identity: shown.and_then(|s| s.recorded),
        start_time: timing.and_then(|t| t.start_time.clone()),
        end_time: timing.and_then(|t| t.end_time.clone()),
        size_bytes: stats.and_then(|s| s.size_bytes),
        bytes_new: stats.and_then(|s| s.bytes_new),
        files_total: stats.and_then(kopiur_api::snapshot::SnapshotStats::total_files),
        files_failed: stats.and_then(|s| s.files_failed),
        // The observed kopia-side pin wins over the request: `spec.pin` is what
        // was asked for, `status.pinned` is what the repository actually holds.
        pinned: status.and_then(|s| s.pinned).unwrap_or(snap.spec.pin),
        deletion_policy: snap.spec.deletion_policy.map(|p| format!("{p:?}")),
        copied_from: status
            .and_then(|s| s.copied_from.as_ref())
            .map(|c| repo_ref_display(&c.repository, Some(&namespace))),
        namespace,
    }
}

/// **Pure.** kopia's upload counters for one run.
fn stats_view(stats: &kopiur_api::snapshot::SnapshotStats) -> SnapshotStatsView {
    SnapshotStatsView {
        size_bytes: stats.size_bytes,
        bytes_new: stats.bytes_new,
        files_new: stats.files_new,
        files_modified: stats.files_modified,
        files_unchanged: stats.files_unchanged,
        files_failed: stats.files_failed,
    }
}

/// **Pure.** Structured failure detail, with kopia's own text redacted.
pub fn failure_view(f: &kopiur_api::common::FailureBlock) -> FailureView {
    FailureView {
        kopia_error_class: Some(f.kopia_error_class.clone()),
        message: Some(redact_text(&f.message)),
        exit_code: f.exit_code,
        retry_recommended: Some(f.retry_recommended),
        op: f.op.clone(),
    }
}

/// **Pure.** Where this snapshot came from and which snapshots are copies of it.
///
/// A copy records the *source* manifest id, which the destination's own id never
/// equals — `snapshot migrate` mints a new one — so the correlation is
/// `copiedFrom.sourceManifestId == this.kopiaSnapshotID`, one direction only.
pub fn view_lineage(snap: &Snapshot, siblings: &[Arc<Snapshot>]) -> Lineage {
    let status = snap.status.as_ref();
    let namespace = snap.metadata.namespace.clone().unwrap_or_default();
    let own_id = status
        .and_then(|s| s.snapshot.as_ref())
        .map(|i| i.kopia_snapshot_id.as_str());
    let copies = own_id
        .map(|id| {
            siblings
                .iter()
                .filter(|other| {
                    other
                        .status
                        .as_ref()
                        .and_then(|s| s.copied_from.as_ref())
                        .is_some_and(|c| c.source_manifest_id == id)
                })
                .map(|other| SnapshotRefView {
                    namespace: other.metadata.namespace.clone().unwrap_or_default(),
                    name: other.metadata.name.clone().unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    let copied_from = status.and_then(|s| s.copied_from.as_ref());
    Lineage {
        copied_from_repository: copied_from
            .map(|c| repo_ref_display(&c.repository, Some(&namespace))),
        source_manifest_id: copied_from.map(|c| c.source_manifest_id.clone()),
        copies,
    }
}

/// **Pure.** Whether the UI may open a browse session against this snapshot, and
/// why not when it may not.
///
/// Browsing needs a kopia manifest that still exists, which is exactly the
/// terminal-with-content phases. Exhaustive over [`SnapshotPhase`] — a new phase
/// must state whether its content is readable before it compiles.
pub fn browsability(snap: &Snapshot) -> (bool, Option<String>) {
    let status = snap.status.as_ref();
    let phase = status.and_then(|s| s.phase.as_ref());
    let has_id = status
        .and_then(|s| s.snapshot.as_ref())
        .is_some_and(|i| !i.kopia_snapshot_id.is_empty());

    let blocker = match phase {
        Some(SnapshotPhase::Succeeded) | Some(SnapshotPhase::Discovered) => {
            if has_id {
                None
            } else {
                Some(
                    "This snapshot has no kopia manifest ID yet. Wait for the operator to finish with it."
                        .to_string(),
                )
            }
        }
        Some(SnapshotPhase::Pending) => {
            Some("This backup has not started, so no files exist to browse yet.".to_string())
        }
        Some(SnapshotPhase::Running) => Some(
            "This backup is still running. Browsing becomes available once it succeeds."
                .to_string(),
        ),
        Some(SnapshotPhase::Failed) => Some(
            "This backup failed, so it wrote no snapshot to browse. Fix the cause below and run \
             it again."
                .to_string(),
        ),
        Some(SnapshotPhase::Deleting) => Some("This snapshot is being deleted.".to_string()),
        Some(SnapshotPhase::Unchanged) => Some(
            "Nothing changed since the previous backup, so no snapshot was written. Browse the \
             previous one."
                .to_string(),
        ),
        Some(SnapshotPhase::Unknown(raw)) => Some(format!(
            "This UI does not recognize phase {raw}. Upgrade kopiur-ui to the operator's \
             version to browse it."
        )),
        None => Some("The operator has not reported on this snapshot yet.".to_string()),
    };
    (blocker.is_none(), blocker)
}

/// **Pure.** Everything the snapshot detail screen shows.
pub fn view_detail(
    snap: &Snapshot,
    siblings: &[Arc<Snapshot>],
    policy: Option<&SnapshotPolicy>,
    policy_snapshots: &[Arc<Snapshot>],
    now: DateTime<Utc>,
    logins: &LoginRepositories,
) -> SnapshotDetail {
    let status = snap.status.as_ref();
    let (browsable, browse_blocker) = browsability(snap);
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    SnapshotDetail {
        row: view_row(snap, logins),
        stats: status.and_then(|s| s.stats.as_ref()).map(stats_view),
        duration_seconds: status
            .and_then(|s| s.timing.as_ref())
            .and_then(|t| t.duration_seconds),
        sources: status
            .and_then(|s| s.resolved.as_ref())
            .map(|r| {
                r.sources
                    .iter()
                    .filter_map(|s| s.source_path.clone().or_else(|| s.pvc.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        lineage: view_lineage(snap, siblings),
        retention_preview: policy
            .and_then(|p| view_retention_preview(snap, p, policy_snapshots, now)),
        failure: status.and_then(|s| s.failure.as_ref()).map(failure_view),
        log_tail: status
            .and_then(|s| s.log_tail.as_deref())
            .map(|t| t.lines().map(redact_text).collect())
            .unwrap_or_default(),
        conditions: conditions_view(conditions),
        gates: gate_hits(conditions, GateScope::covers_snapshot),
        browsable,
        browse_blocker,
    }
}
