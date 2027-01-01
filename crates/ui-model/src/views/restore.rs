//! `Restore` read models: the table row, the detail screen, and its pinned
//! source, target and per-claim progress.

use super::{ConditionView, FailureView, RestorePhaseView, SnapshotRefView};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One row of the restores table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreRow {
    /// `metadata.namespace`.
    pub namespace: String,
    /// `metadata.name`.
    pub name: String,
    /// `status.phase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RestorePhaseView>,
    /// Which `spec.source` variant this restore uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Which `spec.target` variant this restore uses.
    pub target_kind: String,
    /// Repository the snapshot is read from: the one the restore pinned, the one
    /// all of a populator's claims pinned, or the one its spec names, else the
    /// one its source `Snapshot` in the same namespace is in. Absent when none of
    /// them says, and when the claims read different ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The resolved kopia manifest ID being restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kopia_snapshot_id: Option<String>,
    /// RFC3339 instant the last run began: `status.timing.startTime`. Absent
    /// when it was not recorded: the restore has not finished a run, it is a
    /// populator, or an older operator ran it. So absent does not mean it never
    /// ran; read `phase` and `endTime` for that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// RFC3339 instant a finished restore ended: `status.timing.endTime`, else
    /// when its terminal condition was written. Absent while it is not finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    /// Bytes written to the target so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_restored: Option<i64>,
    /// Files written to the target so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_restored: Option<i64>,
    /// Per-claim progress, one entry per target PVC.
    pub claims: Vec<RestoreClaimView>,
}

/// Everything the restore detail screen shows.
///
/// # What is deliberately not here
///
/// **A progress percentage.** `Restore.status.progress` carries
/// `bytesRestored`/`filesRestored` and no total to divide by, so there is
/// nothing to compute one from; the two counters already ride
/// [`RestoreRow`]. A `percent` field would have to be invented, and a restore
/// that showed a fabricated "80%" is worse than one that shows bytes.
///
/// **Per-claim byte counts.** `RestoreClaimStatus` records a phase and a
/// message, not counters, so a populator fan-out's progress is per-claim
/// *state* — which is what [`RestoreClaimView`] already carries on the row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreDetail {
    /// The same fields the table row shows, the per-claim rows included.
    pub row: RestoreRow,
    /// `status.resolved` — what the source was pinned to at admission.
    ///
    /// Absent until resolution runs. A restore never re-resolves, so this is
    /// what the run will actually read, not what the spec asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RestoreSourceView>,
    /// `spec.selection.paths` — a partial restore's selected snapshot paths,
    /// each written to the same relative location in the target. Empty means
    /// the whole snapshot is restored.
    pub selected_paths: Vec<String>,
    /// `status.target` — where the data is actually being written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RestoreTargetView>,
    /// `status.conditions`.
    pub conditions: Vec<ConditionView>,
    /// Failure detail, present when the run failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureView>,
    /// `status.retry` — present once a direct restore's mover has failed to
    /// reach the repository: while it waits to run again, and after it gave up
    /// (`stopped`). A populator restore reports the same per claim, in that
    /// claim's message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RestoreRetryView>,
    /// Last lines of the mover Job's log, redacted. Empty when the run wrote
    /// none.
    pub log_tail: Vec<String>,
}

/// A restore waiting to run again after a repository outage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreRetryView {
    /// Failed attempts so far.
    pub attempts: u32,
    /// `true` when no further attempt will run: the restore gave up
    /// (`repositoryRetry` limits reached, or retries turned off). The next
    /// attempt time is then absent and must not be shown.
    pub stopped: bool,
    /// RFC3339 time of the next attempt; absent once it is due, and always
    /// absent when `stopped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<String>,
    /// Why the last attempt failed, in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
}

/// `Restore.status.resolved` — the source pinned at admission.
///
/// The two fields the row already carries (the repository and the kopia
/// manifest id) are not repeated here: one value, one place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreSourceView {
    /// `Snapshot` when the source resolved to a kopia snapshot, `NoSnapshot`
    /// when it matched none and `onMissingSnapshot: Continue` chose an empty
    /// volume — which is a *successful* restore of nothing, not a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    /// The concrete `Snapshot` resource the source resolved to, when there is
    /// one to navigate to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotRefView>,
    /// RFC3339 timestamp the source was pinned at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<String>,
    /// The resolved kopia identity (`user@host:/path`) the data is read from, as the
    /// policy that wrote it calls itself where that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// The identity kopia recorded, only when it is not [`Self::identity`]: behind a
    /// kopia server with `snapshotIdentity: Login`. It is what kopia's own tools and a
    /// restore by identity take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_identity: Option<String>,
}

/// `Restore.status.target` — the PVC the data lands in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreTargetView {
    /// Name of the `PersistentVolumeClaim` actually written to, created or
    /// pre-existing.
    ///
    /// A name rather than a reference: the controller writes this claim without
    /// a namespace because a restore only ever writes into its own, which is
    /// `RestoreDetail.row.namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc: Option<String>,
    /// The populator handshake's prime PVC, for a `target.populator` restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_prime: Option<String>,
}

/// Per-PVC progress within one restore.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreClaimView {
    /// Name of the target `PersistentVolumeClaim`.
    pub pvc: String,
    /// The claim's restore phase.
    pub phase: String,
    /// Detail for this claim, typically a failure reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
