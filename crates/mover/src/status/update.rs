//! The typed [`StatusUpdate`] payload the mover PATCHes onto a `Snapshot` /
//! `Restore` (progress heartbeat and every terminal outcome), the terminal
//! [`MoverPhase`], and the pure kopia-create-result → CRD stats/timing mapping.

use chrono::{DateTime, Utc};
use kopiur_api::common::{RepositoryRef, ResolvedIdentity};
use kopiur_api::restore::{ResolutionOutcome, ResolvedRestore, RestorePhase};
use kopiur_api::snapshot::SnapshotInfo;
use kopiur_api::{PhaseLabel, SnapshotStats, SnapshotTiming};
use kopiur_kopia::{KopiaError, SnapshotCreateResult};
use serde::{Deserialize, Serialize};

use super::failure::failure_log_tail;
use super::{FailureBlock, failure_block_from_kopia};
use crate::resolve::resolved_identity_of;

/// Map a kopia create result to the CRD `status.stats` shape (`SnapshotStats`).
///
/// We reuse the API type rather than a mover-local struct so the field names
/// stay in lockstep with the `Snapshot` CRD's structural schema. They MUST match:
/// the API server **prunes unknown status fields**, so a drifting name (the old
/// mover-local `totalBytes`/`fileCount`) is silently dropped and `status.stats`
/// lands as `{}` — which is exactly the bug that left `kopiur_snapshot_size_bytes`
/// empty. kopia's snapshot-create summary reports the snapshot's total size and
/// file count, mapped to `sizeBytes`/`filesNew`.
pub(super) fn stats_from_result(r: &SnapshotCreateResult) -> SnapshotStats {
    // Entries kopia couldn't read and EXCLUDED (only non-empty on the exit-0
    // ignore-file-errors path; the fatal exit-1 path never reaches a success status).
    let failed = r.entry_errors().len();
    SnapshotStats {
        size_bytes: Some(r.total_bytes() as i64),
        files_new: Some(r.file_count() as i64),
        files_failed: (failed > 0).then_some(failed as i64),
        ..Default::default()
    }
}

/// Map a kopia create result to the CRD `status.snapshot` (`SnapshotInfo`).
///
/// MUST be the nested `{ kopiaSnapshotID, identity }` shape, not a flat
/// `snapshotId`: the API server prunes unknown status fields, so a flat field is
/// silently dropped and `status.snapshot` never lands — which is exactly why
/// object-store backups recorded `Succeeded` with no snapshot id. The identity
/// comes from kopia's recorded source (`user@host:path`), which the controller
/// pinned via `--override-source`.
fn snapshot_from_result(r: &SnapshotCreateResult) -> SnapshotInfo {
    SnapshotInfo {
        kopia_snapshot_id: r.id.clone(),
        identity: resolved_identity_of(&r.source),
        // Surface the kopia description (`snapshot create --description`) so a
        // produced run's `status.snapshot.description` reflects what was stored.
        // Empty = none recorded = elided from the PATCH.
        description: (!r.description.is_empty()).then(|| r.description.clone()),
    }
}

/// Map a kopia create result's start/end timestamps to the CRD `status.timing`.
pub(super) fn timing_from_result(r: &SnapshotCreateResult) -> SnapshotTiming {
    SnapshotTiming {
        start_time: Some(r.start_time.to_rfc3339()),
        end_time: Some(r.end_time.to_rfc3339()),
        duration_seconds: Some((r.end_time - r.start_time).num_seconds()),
    }
}

/// The phase a mover run reports.
///
/// Only the TERMINAL mover phases live here. There is deliberately no `Running`
/// variant: the periodic heartbeat carries no phase (the controller owns every
/// in-flight phase), so the mover can never emit a `"Running"` the target CR's
/// enum forbids (the Restore 422). See [`StatusUpdate::progress`].
///
/// ```
/// use kopiur_mover::status::MoverPhase;
///
/// assert_eq!(MoverPhase::Succeeded.as_str(), "Succeeded");
/// assert_eq!(MoverPhase::Failed.as_str(), "Failed");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MoverPhase {
    /// The operation completed successfully.
    Succeeded,
    /// The operation failed terminally.
    Failed,
    /// A backup ran to completion but kopia wrote no new manifest, because the
    /// source is byte-identical to the previous snapshot
    /// (`files.ignoreIdenticalSnapshots`).
    ///
    /// A success for every liveness purpose — the source was read and hashed,
    /// and it is protected by the previous snapshot — but this run owns no
    /// kopia manifest, so it must never be reported as `Succeeded`: the
    /// controller would then resolve "its" snapshot and find its predecessor's
    /// (#351).
    Unchanged,
}

impl MoverPhase {
    /// Stable string form for the CR status `phase` field.
    pub fn as_str(&self) -> &'static str {
        match self {
            MoverPhase::Succeeded => "Succeeded",
            MoverPhase::Failed => "Failed",
            MoverPhase::Unchanged => "Unchanged",
        }
    }
}

/// A status update the mover PATCHes onto the CR. This is the payload shape;
/// the kube call wraps it under `{ "status": ... }`.
///
/// [`StatusUpdate::as_patch_body`] nests the payload under `status` for a
/// status-subresource merge PATCH:
///
/// ```
/// use chrono::{DateTime, Utc};
/// use kopiur_mover::status::StatusUpdate;
///
/// let observed_at: DateTime<Utc> = "2026-06-01T12:00:00Z".parse().unwrap();
/// // The periodic heartbeat carries NO phase — the controller owns the
/// // in-flight phase, so the mover never asserts one here.
/// let update = StatusUpdate::progress(observed_at);
/// assert_eq!(update.phase, None);
///
/// let body = update.as_patch_body();
/// assert!(body["status"].get("phase").is_none());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusUpdate {
    /// Current phase, set ONLY by the terminal constructors. The periodic
    /// progress heartbeat leaves it `None`: the controller owns every in-flight
    /// phase (Snapshot→`Running`, Restore→`Restoring`, SnapshotDelete→`Deleting`)
    /// and never reads the mover's, so writing a phase here only risks one the
    /// target CR's enum forbids (the Restore `"Running"` 422). Omitted from the
    /// PATCH when `None`, so the heartbeat never collides with the controller's
    /// phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// When this update was produced.
    pub observed_at: DateTime<Utc>,
    /// The snapshot (CRD `status.snapshot`), once known. Nested `SnapshotInfo`
    /// (`{ kopiaSnapshotID, identity }`) so the API server doesn't prune it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotInfo>,
    /// Timing, on success (CRD `status.timing`, of a `Snapshot` or a `Restore`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<SnapshotTiming>,
    /// Stats, on success (CRD `status.stats`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<SnapshotStats>,
    /// Failure block, on terminal failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureBlock>,
    /// The last lines of the run's output (CRD `status.logTail`), set ONLY by
    /// the terminal constructors — never by `running()` — so it is written once
    /// per terminal transition and cannot churn status. Bounded by
    /// [`kopiur_api::common::MAX_LOG_TAIL_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// The pinned restore resolution (CRD `status.resolved`), set ONLY when the
    /// mover RESOLVED the source itself (object-store `fromPolicy`/`identity` — the
    /// in-Job listing path). The controller never pins these (it can't list the
    /// backend in-process), so the mover writes the outcome here for provenance.
    /// Disjoint from the controller-written phase/conditions subtree, so the merge
    /// PATCH never collides. Absent for controller-resolved restores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedRestore>,
}

impl StatusUpdate {
    /// A periodic progress heartbeat. Deliberately carries NO `phase`: the
    /// controller owns every in-flight phase and never reads the mover's, so
    /// asserting one here only risks sending a value the target CR's enum forbids
    /// (the original Restore `"Running"` 422). `logTail` stays unset — it is
    /// written once, at the terminal transition (the status-churn rule).
    ///
    /// Note: the CRD has a `status.progress` (`RestoreProgress`) field for live
    /// restore counters, but it is intentionally NOT populated here yet — kopia's
    /// restore progress is CR-delimited, human-rounded text with no exact byte
    /// total, so wiring it faithfully is tracked as a follow-up.
    pub fn progress(observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            phase: None,
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            failure: None,
            log_tail: None,
            resolved: None,
        }
    }

    /// A successful backup update from a kopia create result. `logTail` carries
    /// the documented `Snapshot created: <id>` line (ADR §3.4).
    pub fn succeeded_backup(result: &SnapshotCreateResult, observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            phase: Some(MoverPhase::Succeeded.as_str().to_string()),
            observed_at,
            snapshot: Some(snapshot_from_result(result)),
            timing: Some(timing_from_result(result)),
            stats: Some(stats_from_result(result)),
            failure: None,
            log_tail: Some(format!("Snapshot created: {}", result.id)),
            resolved: None,
        }
    }

    /// A completed backup that produced NO new kopia manifest: nothing changed
    /// since the previous snapshot, so kopia deduped it away.
    ///
    /// Deliberately carries no `snapshot`, no `stats` and no `timing`. There is
    /// no manifest to point at, and inventing one — say, by resolving the
    /// newest snapshot for this identity — would hand this CR its
    /// predecessor's manifest, which that CR owns via a finalizer and will
    /// delete when retention prunes it (#351).
    pub fn unchanged_backup(started_at: DateTime<Utc>, observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            phase: Some(MoverPhase::Unchanged.as_str().to_string()),
            observed_at,
            snapshot: None,
            // Timing IS recorded, from the mover's own clock rather than a
            // manifest's. Without an `endTime` the policy's last-backup
            // timestamp would never advance, and `KopiurBackupStale` would page
            // for a source that is simply not changing — the healthy case this
            // whole feature exists to support (#351).
            timing: Some(SnapshotTiming {
                start_time: Some(started_at.to_rfc3339()),
                end_time: Some(observed_at.to_rfc3339()),
                duration_seconds: Some((observed_at - started_at).num_seconds()),
            }),
            // No stats: there is no manifest to measure. The size/duration/file
            // gauges keep describing the last snapshot that actually exists.
            stats: None,
            failure: None,
            log_tail: Some(
                "No files changed since the previous snapshot; no new snapshot was created"
                    .to_string(),
            ),
            resolved: None,
        }
    }

    /// A successful snapshot-delete update (Snapshot finalizer path) with no stats.
    /// The Snapshot CRD's terminal success phase is `Succeeded`.
    pub fn succeeded(observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            phase: Some(MoverPhase::Succeeded.as_str().to_string()),
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            failure: None,
            log_tail: None,
            resolved: None,
        }
    }

    /// A successful snapshot-pin/unpin update that re-stamps `status.snapshot`
    /// with the snapshot's CURRENT manifest id.
    ///
    /// kopia's `UpdateSnapshot` (what `snapshot pin`/`unpin` call) saves a NEW
    /// manifest and deletes the old id, so the id recorded at create time is
    /// stale the moment a snapshot is pinned. The pin mover re-resolves the live
    /// id and reports it here so the finalizer delete and `snapshotRef` restore
    /// target the live manifest, not a deleted one. Touches ONLY `status.snapshot`
    /// (no `timing`/`stats`) so the Merge PATCH never disturbs create-time fields,
    /// and `status.pinned` stays the controller's to write (disjoint subtrees ⇒
    /// no two-writer churn). `logTail` is deterministic (no churn).
    pub fn succeeded_pin(snapshot: SnapshotInfo, observed_at: DateTime<Utc>) -> Self {
        let id = snapshot.kopia_snapshot_id.clone();
        StatusUpdate {
            phase: Some(MoverPhase::Succeeded.as_str().to_string()),
            observed_at,
            snapshot: Some(snapshot),
            timing: None,
            stats: None,
            failure: None,
            log_tail: Some(format!("Snapshot pin reconciled: {id}")),
            resolved: None,
        }
    }

    /// A successful pin/unpin whose new manifest id could not be found. `status.snapshot`
    /// stays as it is, naming the old one, and `logTail` says so.
    pub fn succeeded_pin_unresolved(snapshot_id: &str, observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            log_tail: Some(format!(
                "Snapshot pin reconciled, but the snapshot's new id could not be found, so \
                 status.snapshot.kopiaSnapshotID ({snapshot_id}) may be out of date. Fix: find \
                 the current id with `kubectl kopiur snapshots list`; behind a kopia server, \
                 allow the login to read the snapshots of this identity"
            )),
            ..Self::succeeded(observed_at)
        }
    }

    /// A successful restore update with no stats. The Restore CRD's terminal
    /// success phase is `Completed` — NOT `Succeeded` (the Snapshot phase). Writing
    /// `Succeeded` here is rejected by the apiserver with a 422 (the enum forbids
    /// it), so the phase string is sourced from [`RestorePhase::Completed`] to
    /// stay locked to the CRD. `snapshot_id` is the kopia snapshot that was
    /// restored, surfaced on `status.logTail`.
    pub fn completed(snapshot_id: &str, observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            phase: Some(RestorePhase::Completed.label().to_string()),
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            failure: None,
            log_tail: Some(format!("Restore completed: snapshot {snapshot_id}")),
            resolved: None,
        }
    }

    /// A successful restore the MOVER resolved (object-store `fromPolicy`/`identity`
    /// in-Job path): same terminal `Completed` as [`StatusUpdate::completed`], but
    /// it also pins `status.resolved` with the snapshot the selector resolved to,
    /// since the controller couldn't list the backend in-process to pin it.
    pub fn completed_resolved(
        snapshot_id: &str,
        identity: ResolvedIdentity,
        observed_at: DateTime<Utc>,
    ) -> Self {
        StatusUpdate {
            phase: Some(RestorePhase::Completed.label().to_string()),
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            failure: None,
            log_tail: Some(format!("Restore completed: snapshot {snapshot_id}")),
            resolved: Some(ResolvedRestore {
                resolution: Some(ResolutionOutcome::Snapshot),
                kopia_snapshot_id: Some(snapshot_id.to_string()),
                identity: Some(identity),
                pinned_at: Some(observed_at.to_rfc3339()),
                ..Default::default()
            }),
        }
    }

    /// A successful deploy-or-restore where the selector matched NO snapshot and
    /// `onMissingSnapshot: Continue` was in effect: the target is left empty and
    /// `status.resolved` pins the `NoSnapshot` outcome so a later-appearing
    /// snapshot can never silently retarget this Restore.
    pub fn completed_empty(observed_at: DateTime<Utc>) -> Self {
        StatusUpdate {
            phase: Some(RestorePhase::Completed.label().to_string()),
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            failure: None,
            log_tail: Some(
                "Restore completed: no snapshot matched the source; left the target \
                 empty (deploy-or-restore)"
                    .to_string(),
            ),
            resolved: Some(ResolvedRestore {
                resolution: Some(ResolutionOutcome::NoSnapshot),
                pinned_at: Some(observed_at.to_rfc3339()),
                ..Default::default()
            }),
        }
    }

    /// This terminal restore update, with when the run took place
    /// (`Restore.status.timing`), completed or failed.
    pub fn with_restore_timing(mut self, started_at: DateTime<Utc>) -> Self {
        self.timing = Some(SnapshotTiming {
            start_time: Some(started_at.to_rfc3339()),
            end_time: Some(self.observed_at.to_rfc3339()),
            // `Restore.status.timing` has no duration field.
            duration_seconds: None,
        });
        self
    }

    /// This completed restore, with the repository it read
    /// (`status.resolved.repository`), whoever resolved the snapshot. The
    /// controller pins one too, but before the launch, and the source can have
    /// moved to another repository since. `None` (a controller older than the
    /// field) leaves the pin as it is.
    pub fn with_restored_repository(mut self, repository: Option<&RepositoryRef>) -> Self {
        if let Some(repository) = repository {
            self.resolved.get_or_insert_default().repository = Some(repository.clone());
        }
        self
    }

    /// A terminal-failure update from a kopia error. `logTail` mirrors the
    /// failure's message + stderr tail so `kubectl get -o yaml` shows the
    /// actionable text without digging into the (possibly reaped) Job pod.
    pub fn failed(err: &KopiaError, observed_at: DateTime<Utc>) -> Self {
        let failure = failure_block_from_kopia(err);
        StatusUpdate {
            phase: Some(MoverPhase::Failed.as_str().to_string()),
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            log_tail: Some(failure_log_tail(&failure)),
            failure: Some(failure),
            resolved: None,
        }
    }

    /// A terminal-failure update from a typed mover error — same JSON shape as
    /// [`StatusUpdate::failed`], but the message names which operation failed
    /// and non-kopia failures (work spec, credentials, …) are representable.
    pub fn failed_mover(err: &crate::error::MoverError, observed_at: DateTime<Utc>) -> Self {
        let failure = FailureBlock::from(err);
        StatusUpdate {
            phase: Some(MoverPhase::Failed.as_str().to_string()),
            observed_at,
            snapshot: None,
            timing: None,
            stats: None,
            log_tail: Some(failure_log_tail(&failure)),
            failure: Some(failure),
            resolved: None,
        }
    }

    /// Wrap this update as the `{ "status": ... }` merge-patch body kube
    /// expects for a status subresource PATCH.
    pub fn as_patch_body(&self) -> serde_json::Value {
        self.as_patch_body_for(None)
    }

    /// The merge-patch body, scoped to one claim of a fanned-out populator
    /// `Restore` when `claim_key` is set (#443).
    ///
    /// `None` — the classic flow: `{ "status": { …everything… } }`, byte-identical
    /// to every prior operator.
    ///
    /// `Some(key)` — this run populates ONE claiming PVC of a `Restore` that has
    /// several. The body nests under `status.claims.<key>`, which a JSON merge
    /// patch merges (arrays are replaced, maps are merged), so N concurrent
    /// populate movers each touch only their own key. `phase` is **dropped**: the
    /// controller derives every claim's phase from the observed handshake and
    /// aggregates them into the Restore's own phase, so a mover-asserted claim
    /// phase could only fight it (the same reasoning that keeps `phase` off the
    /// progress heartbeat). `timing` is dropped too: a claim record has none.
    pub fn as_patch_body_for(&self, claim_key: Option<&str>) -> serde_json::Value {
        // `expect`, not a silent empty-object fallback: degrading here would post a
        // patch that says nothing about a finished claim, leaving the controller to
        // re-drive it forever with no error anywhere. `StatusUpdate` is `Option`s
        // over strings, a `DateTime<Utc>` and derived structs — no custom
        // `Serialize` — so `to_value` is infallible and always yields an object.
        let mut body = serde_json::to_value(self)
            .expect("StatusUpdate serializes: plain Options, no custom Serialize");
        // A merge patch keeps what it does not mention, so a cluster-scoped
        // repository must clear the namespace of the pin it replaces.
        if let Some(repository) = body
            .pointer_mut("/resolved/repository")
            .and_then(serde_json::Value::as_object_mut)
        {
            repository
                .entry("namespace")
                .or_insert(serde_json::Value::Null);
        }
        let Some(key) = claim_key else {
            return serde_json::json!({ "status": body });
        };
        match body.as_object_mut() {
            Some(obj) => {
                obj.remove("phase");
                obj.remove("timing");
            }
            None => unreachable!("a struct serializes to a JSON object, got {body}"),
        }
        serde_json::json!({ "status": { "claims": { key: body } } })
    }
}
