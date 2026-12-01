//! Status types the mover PATCHes onto the `Snapshot`/`Restore` `.status`
//! subresource, plus the **pure** mapping from kopia results/errors to those
//! types.
//!
//! The pure mapping (`KopiaError → FailureBlock`, `SnapshotCreateResult →
//! `kopiur_api::SnapshotStats`/`SnapshotTiming`) is unit-testable with no cluster.
//! The stats/timing types are the CRD's own (not mover-local) so their field
//! names cannot drift from the structural schema — a mismatch is silently pruned
//! by the API server. The actual kube PATCH lives in a thin function gated so
//! tests don't need a client.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use kopiur_api::common::ResolvedIdentity;
use kopiur_api::restore::{ResolutionOutcome, ResolvedRestore, RestorePhase};
use kopiur_api::snapshot::SnapshotInfo;
use kopiur_api::{Diagnostic, PhaseLabel, SnapshotStats, SnapshotTiming};
use kopiur_kopia::{KopiaError, MaintenanceMode, SnapshotCreateResult};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::error::{MoverError, Result};
use crate::workspec::{self, MaintenanceOp, MoverWorkSpec};

/// Map a kopia create result to the CRD `status.stats` shape (`SnapshotStats`).
///
/// We reuse the API type rather than a mover-local struct so the field names
/// stay in lockstep with the `Snapshot` CRD's structural schema. They MUST match:
/// the API server **prunes unknown status fields**, so a drifting name (the old
/// mover-local `totalBytes`/`fileCount`) is silently dropped and `status.stats`
/// lands as `{}` — which is exactly the bug that left `kopiur_snapshot_size_bytes`
/// empty. kopia's snapshot-create summary reports the snapshot's total size and
/// file count, mapped to `sizeBytes`/`filesNew`.
fn stats_from_result(r: &SnapshotCreateResult) -> SnapshotStats {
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
        identity: ResolvedIdentity {
            username: r.source.user_name.clone(),
            hostname: r.source.host.clone(),
            source_path: Some(r.source.path.clone()),
        },
        // Surface the kopia description (`snapshot create --description`) so a
        // produced run's `status.snapshot.description` reflects what was stored.
        // Empty = none recorded = elided from the PATCH.
        description: (!r.description.is_empty()).then(|| r.description.clone()),
    }
}

/// Map a kopia create result's start/end timestamps to the CRD `status.timing`.
fn timing_from_result(r: &SnapshotCreateResult) -> SnapshotTiming {
    SnapshotTiming {
        start_time: Some(r.start_time.to_rfc3339()),
        end_time: Some(r.end_time.to_rfc3339()),
        duration_seconds: Some((r.end_time - r.start_time).num_seconds()),
    }
}

/// The structured terminal-failure block (ADR §4.10), re-exported from
/// `kopiur-api` so the field names are the CRD's own — the API server prunes a
/// status field the schema doesn't define, which is exactly how the original
/// mover-local `FailureBlock` was silently lost (`SnapshotStatus` had no
/// `failure` property until the API type landed).
pub use kopiur_api::common::FailureBlock;

/// Build a [`FailureBlock`] from a bare kopia error; the class, stderr tail,
/// exit code, and retry hint all carry through. (A free function, not
/// `From<&KopiaError>`: both types are foreign here, so the impl would violate
/// the orphan rule.)
///
/// ```
/// use kopiur_kopia::{KopiaError, KopiaErrorClass};
/// use kopiur_mover::status::failure_block_from_kopia;
///
/// let err = KopiaError::NonZeroExit {
///     args: "repository connect".into(),
///     code: Some(1),
///     class: KopiaErrorClass::AuthFailure,
///     stderr_tail: "invalid repository password".into(),
/// };
/// let fb = failure_block_from_kopia(&err);
/// assert_eq!(fb.kopia_error_class, "AuthFailure");
/// assert_eq!(fb.exit_code, Some(1));
/// assert_eq!(fb.stderr_tail.as_deref(), Some("invalid repository password"));
/// // A wrong password is not worth a blind retry.
/// assert!(!fb.retry_recommended);
/// ```
pub fn failure_block_from_kopia(err: &KopiaError) -> FailureBlock {
    let class = err.class();
    let exit_code = match err {
        KopiaError::NonZeroExit { code, .. } => *code,
        _ => None,
    };
    FailureBlock {
        kopia_error_class: class.as_str().to_string(),
        message: err.to_string(),
        stderr_tail: err.stderr_tail().map(str::to_string),
        exit_code,
        retry_recommended: class.is_retryable(),
        // No `KopiaOp` in scope here — the bare `KopiaError` carries only its
        // raw argv string, not the mover's stable op label. Callers that know
        // the op wrap the error in `MoverError::Kopia` first (see the
        // `From<&MoverError>` impl below, which does populate `op`).
        op: None,
    }
}

impl From<&crate::error::MoverError> for FailureBlock {
    /// Map a typed mover failure to the persisted block. The structured error
    /// is stringified **only here**, at the status surface; a kopia-backed
    /// failure carries its stderr tail and exit code through, and the class +
    /// retry hint always come from [`MoverError::kopia_class`]
    /// (`crate::error::MoverError::kopia_class`) so they cannot drift from the
    /// message.
    fn from(err: &crate::error::MoverError) -> Self {
        use crate::error::MoverError;
        // `op` is the stable label of the kopia invocation that failed
        // ([`KopiaOp::as_str`](crate::error::KopiaOp::as_str)); everything
        // else failed outside a kopia invocation, so there is no op to record.
        let (stderr_tail, exit_code, op) = match err {
            MoverError::Kopia { op, source } => (
                source.stderr_tail().map(str::to_string),
                match source {
                    KopiaError::NonZeroExit { code, .. } => *code,
                    KopiaError::Spawn { .. }
                    | KopiaError::Json { .. }
                    | KopiaError::EmptyOutput { .. }
                    // kopia was killed on purpose, so its exit code says nothing
                    // about the failure — the producer's does, and it is in the
                    // message. Same for a producer that wrote nothing: kopia never
                    // got to EOF, so there is no exit status of its own to report.
                    | KopiaError::StdinProducerFailed { .. }
                    | KopiaError::StdinProducerWroteNothing { .. }
                    // The CONSUMER's pipe broke, not kopia's. kopia may still be
                    // mid-stream when we give up on the sink, so whatever it exits
                    // with describes the teardown, not the failure.
                    | KopiaError::OutputSink { .. }
                    | KopiaError::Timeout { .. } => None,
                },
                Some(op.as_str().to_string()),
            ),
            MoverError::BootstrapFailed { .. }
            | MoverError::WorkSpecPathMissing
            | MoverError::WorkSpecRead { .. }
            | MoverError::WorkSpecParse { .. }
            | MoverError::ServerSpecPathMissing
            | MoverError::ServerSpecRead { .. }
            | MoverError::ServerSpecParse { .. }
            | MoverError::CredentialStagingDir { .. }
            | MoverError::CredentialWrite { .. }
            | MoverError::ReadyMarkerWrite { .. }
            | MoverError::VerifyNoSnapshot { .. }
            | MoverError::RestoreNoSnapshot { .. }
            | MoverError::RestoreAsOfInvalid { .. }
            | MoverError::RestorePathsMissing { .. }
            | MoverError::PartialRestoreInvalid { .. }
            | MoverError::RestoreTargetDir { .. }
            | MoverError::RestoreTargetSymlink { .. }
            | MoverError::ScratchNotWritable { .. }
            // A failed dump command / unresolvable pod is the user's config, not a
            // transient fault: re-running the same Job re-runs the same command.
            | MoverError::StreamPodResolve { .. }
            | MoverError::StreamExecFailed { .. }
            | MoverError::SuccessExprFalse { .. }
            | MoverError::SuccessExprEval { .. }
            | MoverError::KubeClient { .. }
            | MoverError::StatusPatch { .. }
            | MoverError::StatusRead { .. }
            | MoverError::ResultSerialize { .. }
            | MoverError::ResultConfigMapPatch { .. }
            | MoverError::Telemetry(_)
            | MoverError::BatchDeleteIncomplete { .. }
            | MoverError::DestPasswordMissing { .. }
            | MoverError::SeedPasswordMissing { .. }
            | MoverError::MigrateIncomplete { .. }
            | MoverError::CopyCrSyncIncomplete { .. }
            | MoverError::ReplicationCrList { .. }
            | MoverError::PruneIncomplete { .. } => (None, None, None),
        };
        FailureBlock {
            kopia_error_class: err.kopia_class().as_str().to_string(),
            message: err.to_string(),
            stderr_tail,
            exit_code,
            retry_recommended: err.retry_recommended(),
            op,
        }
    }
}

/// Truncate to the LAST [`MAX_LOG_TAIL_BYTES`] bytes (the newest output is the
/// actionable part), cutting on a `char` boundary and preferring to start at the
/// first whole line after the cut. Pure.
pub fn capped_tail(s: &str) -> String {
    use kopiur_api::common::MAX_LOG_TAIL_BYTES;
    if s.len() <= MAX_LOG_TAIL_BYTES {
        return s.to_string();
    }
    let mut start = s.len() - MAX_LOG_TAIL_BYTES;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    let tail = &s[start..];
    // Prefer starting on a whole line, as long as that doesn't eat most of the tail.
    match tail.find('\n') {
        Some(nl) if nl + 1 < tail.len() && nl < MAX_LOG_TAIL_BYTES / 8 => {
            tail[nl + 1..].to_string()
        }
        _ => tail.to_string(),
    }
}

/// The `logTail` text for a terminal failure: the actionable message plus the
/// kopia stderr tail (when present), capped. Deterministic given the failure —
/// no timestamps — so a re-patch of the same outcome cannot churn status.
fn failure_log_tail(failure: &FailureBlock) -> String {
    match failure.stderr_tail.as_deref() {
        Some(stderr) if !stderr.is_empty() => {
            capped_tail(&format!("{}\n{}", failure.message, stderr))
        }
        _ => capped_tail(&failure.message),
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
    /// Timing, on success (CRD `status.timing`).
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
    /// progress heartbeat).
    pub fn as_patch_body_for(&self, claim_key: Option<&str>) -> serde_json::Value {
        let Some(key) = claim_key else {
            return serde_json::json!({ "status": self });
        };
        // `expect`, not a silent empty-object fallback: degrading here would post a
        // patch that says nothing about a finished claim, leaving the controller to
        // re-drive it forever with no error anywhere. `StatusUpdate` is `Option`s
        // over strings, a `DateTime<Utc>` and derived structs — no custom
        // `Serialize` — so `to_value` is infallible and always yields an object.
        let mut body = serde_json::to_value(self)
            .expect("StatusUpdate serializes: plain Options, no custom Serialize");
        match body.as_object_mut() {
            Some(obj) => {
                obj.remove("phase");
            }
            None => unreachable!("a struct serializes to a JSON object, got {body}"),
        }
        serde_json::json!({ "status": { "claims": { key: body } } })
    }
}

/// `{ "status": ... }` body for a successful verification.
///
/// `stamp_key: None` (the classic flat flow — one repository, one verification
/// member): stamp the flat `lastVerified` and a `Verified=True` condition —
/// byte-identical to every prior operator.
///
/// `stamp_key: Some(key)` (one cell of a (repository x member) grid: #368's
/// per-repository dimension, #456's per-member dimension, or both): stamp ONLY
/// `verificationStamps[<key>]`. A JSON merge patch merges *map keys* but
/// replaces *arrays*, so the entry-keyed map is what lets two concurrent cells
/// land without clobbering each other — writing the flat field or the
/// `status.verification` Vec from here would lose one cell's result (and the
/// flat field's grid meaning is the controller's MIN across cells, which one
/// mover cannot compute). No condition either: the conditions array is
/// replace-on-merge, so concurrent writers must not touch it — the controller
/// folds the stamps and owns conditions.
pub fn verify_ok_body(
    tier: &str,
    stamp_key: Option<&str>,
    now: &chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    let ts = now.to_rfc3339();
    match stamp_key {
        None => serde_json::json!({
            "status": {
                "lastVerified": ts,
                "conditions": [{
                    "type": "Verified",
                    "status": "True",
                    "reason": "VerificationSucceeded",
                    "message": format!("{tier} verification succeeded"),
                    "lastTransitionTime": ts,
                    "observedGeneration": 0,
                }],
            }
        }),
        Some(key) => serde_json::json!({
            "status": {
                "verificationStamps": { key: ts },
            }
        }),
    }
}

/// The `{ "status": ... }` body for a failed verification, or `None` when this
/// run must not write one.
///
/// `stamp_key` is the SAME discriminator [`verify_ok_body`] takes, and for the
/// same reason:
///
/// * `None` (the classic flat flow — one repository, one verification member):
///   there is exactly ONE verify mover per policy, so it owns the conditions
///   array and reports `Verified=False` — byte-identical to every prior
///   operator.
/// * `Some(_)` (one cell of a (repository x member) grid): write NOTHING. A
///   JSON merge patch REPLACES arrays, and #456's fan-out means N concurrent
///   movers per policy; a bare `conditions` array from each of them clobbers
///   its siblings and erases the controller's own `Ready` row. The success path
///   already omits the array for exactly this reason, so the failure path must
///   too — a writer that cannot write safely must not write.
///
/// A failed cell is NOT silent: its Job is `Failed` (pod logs retained to its
/// TTL, and `verify_step` reads the terminal state), its stamp is never
/// written, so the controller's fold cannot advance `lastVerified` for the
/// repository — which is what `kopiur_snapshot_verified` staleness alerting
/// watches — and the mover logs the classified error before exiting non-zero.
pub fn verify_failed_body(stamp_key: Option<&str>, message: &str) -> Option<serde_json::Value> {
    match stamp_key {
        Some(_) => None,
        None => Some(serde_json::json!({
            "status": {
                "conditions": [{
                    "type": "Verified",
                    "status": "False",
                    "reason": "VerificationFailed",
                    "message": message,
                    "lastTransitionTime": chrono::Utc::now().to_rfc3339(),
                    "observedGeneration": 0,
                }],
            }
        })),
    }
}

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
    push_incomplete_skipped(&mut msg, stats);
    msg
}

/// The `Ready=True` message when no source identity matched the selection.
/// Still names skipped incomplete manifests: a source holding ONLY checkpoints
/// (an interrupted first backup) selects nothing, and saying just "nothing to
/// replicate" would hide the abandoned upload (#477).
pub fn snapshot_replicate_no_match_message(stats: &SnapshotReplicationRunStats) -> String {
    let mut msg = "no source identities matched the selection; nothing to replicate".to_string();
    push_incomplete_skipped(&mut msg, stats);
    msg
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

/// What a successful maintenance run measured about the repository, for
/// [`maintenance_ran_body`]. A sub-object rather than positional `Option<i64>`
/// arguments so the two figures — which are both nullable integers — cannot be
/// silently transposed at a call site.
///
/// Every field is best-effort: `kopia maintenance run` emits no machine-readable
/// result, so each figure comes from a follow-up kopia call that must never turn
/// a successful run into a failed Job. `None` is therefore "not measured", and is
/// written as an omitted key, never as `0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceObservations {
    /// Bytes of backend storage the run actually freed, from the
    /// `kopia maintenance info` run-history delta
    /// ([`kopiur_kopia::reclaimed_bytes_since`]).
    pub reclaimed_bytes: Option<i64>,
    /// Content-index blob count re-counted after the run (`kopia index list`).
    ///
    /// The repository reconcilers adopt this when it is newer than their own
    /// bootstrap observation, so the `IndexBlobHealth` warning stops quoting a
    /// pre-compaction number (#458).
    pub index_blob_count: Option<i64>,
}

/// `{ "status": ... }` body for a successful maintenance run. A full run also
/// advances the quick clock (full subsumes quick).
///
/// `lastContentReclaimedBytes` is stamped on **only the mode that actually
/// ran**, and is written on EVERY successful run — as a number when the run was
/// measured, and as an explicit `null` when it was not.
///
/// The `null` matters as much as the number. This is a merge patch, so an
/// omitted key leaves whatever was there before; a bumped `lastRunAt` beside the
/// PREVIOUS run's byte figure reads as "this run reclaimed 3.9 GB" for a run
/// whose figure is unknown, which is the exact class of lie #458 was filed
/// about. `null` removes the key instead, so an unmeasured run reports nothing
/// rather than someone else's number. Two paths reach it: a post-run
/// `maintenance info` that failed or timed out, and — permanently — a quick run
/// on a repository using the epoch index manager, which deletes no blobs.
///
/// The same reasoning covers the other direction: on a full run the subsumed
/// quick block also carries an explicit `null`, because its `lastRunAt` is being
/// bumped by a run that was not a quick run.
///
/// The field was previously hardcoded to `0`, which reported "reclaimed
/// nothing" for a run that freed gigabytes. `0` now means a measured zero, and
/// absent means unmeasured; they are never conflated.
pub fn maintenance_ran_body(
    op: &MaintenanceOp,
    now: &chrono::DateTime<chrono::Utc>,
    obs: &MaintenanceObservations,
) -> serde_json::Value {
    let ts = now.to_rfc3339();
    // The block for the mode that ran: it owns the measured figures. The key is
    // ALWAYS present — `null` when unmeasured, so the merge patch CLEARS a
    // previous run's figure rather than leaving it beside the new `lastRunAt`.
    let ran = serde_json::json!({
        "lastRunAt": ts,
        "lastContentReclaimedBytes": obs.reclaimed_bytes,
    });
    let mut status = serde_json::json!({
        "ownership": { "owner": op.owner, "claimedAt": ts },
        "conditions": [lease_condition_body("True", "LeaseClaimed", "maintenance lease claimed", now)],
    });
    // The recount is mode-independent — it describes the repository, not this
    // run's kind — so it sits at the top of the status rather than inside the
    // per-mode block, and carries its own timestamp so the repository
    // reconcilers can tell it apart from their own (older) bootstrap
    // observation. Omitted entirely when the recount did not complete: a `0`
    // here would read as a perfectly healthy index.
    if let Some(count) = obs.index_blob_count {
        status["observedIndexBlobs"] = serde_json::json!({ "count": count, "observedAt": ts });
    }
    match op.mode {
        MaintenanceMode::Quick => {
            status["quick"] = ran;
        }
        MaintenanceMode::Full => {
            // Clock-only for quick, plus the explicit clear described above.
            status["quick"] =
                serde_json::json!({ "lastRunAt": ts, "lastContentReclaimedBytes": null });
            status["full"] = ran;
        }
    }
    serde_json::json!({ "status": status })
}

/// `{ "status": ... }` body when the lease is held by another owner (yield /
/// prompt): record the observed holder and a `LeaseOwned=False` condition.
pub fn lease_blocked_body(owner: &str, reason: &str, message: &str) -> serde_json::Value {
    serde_json::json!({
        "status": {
            "ownership": { "owner": owner },
            "conditions": [lease_condition_body("False", reason, message, &chrono::Utc::now())],
        }
    })
}

/// `{ "status": ... }` body for a failed kopia maintenance call.
pub fn maintenance_failed_body(e: &KopiaError) -> serde_json::Value {
    maintenance_failure_body(e.class(), "run")
}

/// [`maintenance_failed_body`] for a maintenance step whose typed cause is a
/// [`MoverError`] rather than a bare [`KopiaError`] — the repository throttle
/// applied right after the maintenance connect. Same condition shape; the class
/// comes from the error's own classification
/// ([`MoverError::kopia_class`](crate::error::MoverError::kopia_class)) so the
/// controller's retry hint cannot drift from the message.
pub fn maintenance_failed_body_from_mover(e: &MoverError) -> serde_json::Value {
    maintenance_failure_body(e.kopia_class(), "throttle")
}

/// The one `MaintenanceFailed` condition body, so the two constructors above
/// cannot drift in reason, wording or timestamp shape. `step` names which
/// maintenance step failed (`"run"` vs the post-connect `"throttle"`), so the
/// condition still tells them apart.
///
/// The message is built from the STABLE per-class [`summary`](kopiur_kopia::KopiaErrorClass::summary)
/// — not the raw error `Display` — for the same two reasons repository conditions
/// use it (see `repository.rs`): it is actionable per class, and it is byte-stable
/// across repeated failures, so re-patching an unchanged `MaintenanceFailed` does
/// not churn status. The volatile kopia detail (stderr tail, exit code) stays in
/// the Job/pod logs. This replaces the old triple-nested
/// `maintenance failed (class X): <op> failed (class X): kopia … failed (…): …`.
fn maintenance_failure_body(class: kopiur_kopia::KopiaErrorClass, step: &str) -> serde_json::Value {
    let message = Diagnostic::new(format!("kopia maintenance {step} failed"))
        .because(class.summary())
        .to_string();
    serde_json::json!({
        "status": {
            "conditions": [lease_condition_body(
                "False",
                "MaintenanceFailed",
                &message,
                &chrono::Utc::now(),
            )],
        }
    })
}

/// A single `LeaseOwned` condition. The codebase uses a single-element
/// `conditions` array (last-writer-wins for the salient state) for `Maintenance`.
pub fn lease_condition_body(
    status: &str,
    reason: &str,
    message: &str,
    now: &chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    serde_json::json!({
        "type": kopiur_api::maintenance::LEASE_OWNED_CONDITION,
        "status": status,
        "reason": reason,
        "message": message,
        "lastTransitionTime": now.to_rfc3339(),
        "observedGeneration": 0,
    })
}

/// A thin, best-effort wrapper around the kube status PATCH. Kept separate from
/// the pure mapping so `main`'s correctness lives in the unit-tested layers.
/// When no cluster is reachable, status updates are logged instead.
pub struct StatusReporter {
    inner: Option<Arc<Mutex<KubeStatusReporter>>>,
    target: workspec::TargetRef,
}

impl StatusReporter {
    /// Build a reporter that ALWAYS logs and NEVER PATCHes, regardless of
    /// whether an in-cluster kube client happens to be reachable.
    ///
    /// Unlike [`Self::try_new`]'s best-effort fallback (which only degrades
    /// to logging when a kube client can't be built), this never even
    /// attempts one — for operations whose `targetRef` names no CR the
    /// controller owns and for which the mover is deliberately NOT granted
    /// RBAC to PATCH (e.g. `SnapshotDeleteBatch`, whose `targetRef` names the
    /// Job itself).
    pub fn log_only(target: workspec::TargetRef) -> Self {
        StatusReporter {
            inner: None,
            target,
        }
    }

    /// Build a reporter for the work spec's target, falling back to a
    /// log-only reporter when no kube client is reachable.
    pub async fn try_new(spec: &MoverWorkSpec) -> Self {
        let target = spec.target_ref.clone();
        match KubeStatusReporter::try_new(&target).await {
            Ok(r) => StatusReporter {
                inner: Some(Arc::new(Mutex::new(r))),
                target,
            },
            Err(e) => {
                warn!(
                    error = %e,
                    "no kube client; status updates will be logged, not PATCHed"
                );
                StatusReporter {
                    inner: None,
                    target,
                }
            }
        }
    }

    /// Report a status update — PATCHed to the cluster when a client is
    /// available, otherwise logged (best-effort; PATCH failures are logged).
    pub async fn report(&self, update: &StatusUpdate) {
        match &self.inner {
            Some(r) => {
                let mut guard = r.lock().await;
                if let Err(e) = guard.patch(update).await {
                    warn!(error = %e, target = %self.target.name, "status PATCH failed");
                }
            }
            None => {
                info!(
                    target = %self.target.name,
                    phase = update.phase.as_deref().unwrap_or("progress"),
                    "status update (no cluster): {}",
                    serde_json::to_string(update).unwrap_or_default()
                );
            }
        }
    }

    /// Read the target's currently-pinned `status.resolved`, if any. Used by the
    /// in-Job restore resolver to reuse a snapshot a PRIOR pod attempt already
    /// pinned (deterministic across Job retries) instead of re-resolving "latest".
    /// The read goes through the `/status` subresource, the one resource the
    /// least-privilege mover role grants `get` on (#401 — a base-object GET is
    /// Forbidden under that role). Best-effort: returns `None` when there's no
    /// client or the read fails.
    pub async fn resolved(&self) -> Option<ResolvedRestore> {
        let r = self.inner.as_ref()?;
        let guard = r.lock().await;
        match guard.read_resolved().await {
            Ok(v) => v,
            Err(e) => {
                warn!(error = %e, target = %self.target.name, "status.resolved read failed");
                None
            }
        }
    }

    /// Pin `resolved` to the target's `status.resolved` via a resolved-only merge
    /// PATCH (no `phase`, so it never trips the Restore phase enum). The in-Job
    /// resolver calls this BEFORE restoring so the chosen snapshot is durably
    /// recorded — a retry reuses it, the controller adopts it (pin-once), and the
    /// outcome survives a later failure of the terminal status PATCH. Best-effort.
    pub async fn pin_resolved(&self, resolved: &ResolvedRestore) {
        match &self.inner {
            Some(r) => {
                let mut guard = r.lock().await;
                if let Err(e) = guard.pin_resolved(resolved).await {
                    warn!(error = %e, target = %self.target.name, "status.resolved pin failed");
                }
            }
            None => info!(
                target = %self.target.name,
                "status.resolved pin (no cluster): {}",
                serde_json::to_string(resolved).unwrap_or_default()
            ),
        }
    }
}

/// The real kube PATCH path. Uses a dynamic API so the mover does not need to
/// depend on the typed CRD structs (it PATCHes a merge body under `.status`).
pub struct KubeStatusReporter {
    api: kube::Api<kube::api::DynamicObject>,
    kind: String,
    namespace: String,
    name: String,
    /// `TargetRef::claim_key` — when set, every read and write this reporter
    /// makes is scoped to `status.claims.<key>` instead of the top level (#443).
    claim_key: Option<String>,
}

impl KubeStatusReporter {
    /// Build the dynamic-API reporter for `target`, erroring when no kube
    /// client can be constructed.
    pub async fn try_new(target: &workspec::TargetRef) -> Result<Self> {
        let client =
            kube::Client::try_default()
                .await
                .map_err(|source| MoverError::KubeClient {
                    source: Box::new(source),
                })?;
        Ok(Self::from_client(client, target))
    }

    /// Build the reporter around an existing client. The seam the unit tests
    /// inject a mock service through ([`kube::Client::new`]); production goes
    /// via [`Self::try_new`].
    fn from_client(client: kube::Client, target: &workspec::TargetRef) -> Self {
        use kube::core::{ApiResource, GroupVersionKind};

        let (group, version) = split_api_version(&target.api_version);
        let gvk = GroupVersionKind::gvk(&group, &version, &target.kind);
        let ar = ApiResource::from_gvk(&gvk);
        // ClusterRepository is the one cluster-scoped mover target kind: a
        // namespaced API would build `/namespaces/<ns>/clusterrepositories/...`,
        // a path that does not exist, so every status call would 404 into the
        // best-effort warn. No operation reaches this today (the only
        // ClusterRepository targetRef is the bootstrap work-spec, and the
        // bootstrap flow reports via its result ConfigMap, never a
        // StatusReporter) — this keeps the trap from going live with a future op.
        let api = if target.kind == "ClusterRepository" {
            kube::Api::<kube::api::DynamicObject>::all_with(client, &ar)
        } else {
            kube::Api::<kube::api::DynamicObject>::namespaced_with(client, &target.namespace, &ar)
        };
        KubeStatusReporter {
            api,
            kind: target.kind.clone(),
            namespace: target.namespace.clone(),
            name: target.name.clone(),
            claim_key: target.claim_key.clone(),
        }
    }

    /// PATCH the update's `.status` merge body onto the target object — nested
    /// under `status.claims.<claimKey>` for one claim of a fanned-out populator
    /// restore (#443).
    pub async fn patch(&mut self, update: &StatusUpdate) -> Result<()> {
        use kube::api::{Patch, PatchParams};
        let body = update.as_patch_body_for(self.claim_key.as_deref());
        self.api
            .patch_status(&self.name, &PatchParams::default(), &Patch::Merge(&body))
            .await
            .map_err(|source| MoverError::StatusPatch {
                kind: self.kind.clone(),
                namespace: self.namespace.clone(),
                name: self.name.clone(),
                source: Box::new(source),
            })?;
        Ok(())
    }

    /// GET the target THROUGH THE `/status` SUBRESOURCE (which returns the full
    /// object) and deserialize its `status.resolved`, if present.
    ///
    /// The subresource route is load-bearing, not a style choice (#401): the
    /// least-privilege mover role grants `get` only on `{crd}/status`, never on
    /// the base resource, so a base-object GET is Forbidden in every real
    /// install and the retry-determinism this read exists for silently never
    /// works. A NotFound (CR deleted mid-run) is "no pin", matching the old
    /// `get_opt` semantics; any other failure is a [`MoverError::StatusRead`]
    /// so the log names the rejected GET rather than a PATCH.
    async fn read_resolved(&self) -> Result<Option<ResolvedRestore>> {
        let obj = match self.api.get_status(&self.name).await {
            Ok(obj) => Some(obj),
            // `is_not_found()` (reason == "NotFound"), not a bare 404 check:
            // a non-NotFound 404 (e.g. the CRD or API path absent) is a real
            // misconfiguration and must surface, not read as "no pin yet".
            Err(kube::Error::Api(status)) if status.is_not_found() => None,
            Err(source) => {
                return Err(MoverError::StatusRead {
                    kind: self.kind.clone(),
                    namespace: self.namespace.clone(),
                    name: self.name.clone(),
                    source: Box::new(source),
                });
            }
        };
        Ok(obj
            .and_then(|o| resolved_at(o.data.get("status"), self.claim_key.as_deref()))
            .and_then(|v| serde_json::from_value(v).ok()))
    }

    /// Resolved-only `.status` merge PATCH (no `phase`), pinning `status.resolved`
    /// — or `status.claims.<claimKey>.resolved` for a claim-scoped run (#443),
    /// so one claim's pin can never be read as another's.
    async fn pin_resolved(&mut self, resolved: &ResolvedRestore) -> Result<()> {
        use kube::api::{Patch, PatchParams};
        let body = pin_resolved_body(resolved, self.claim_key.as_deref());
        self.api
            .patch_status(&self.name, &PatchParams::default(), &Patch::Merge(&body))
            .await
            .map_err(|source| MoverError::StatusPatch {
                kind: self.kind.clone(),
                namespace: self.namespace.clone(),
                name: self.name.clone(),
                source: Box::new(source),
            })?;
        Ok(())
    }
}

/// The `resolved` value inside a fetched `.status`, from the top level or from
/// this run's own claim entry (#443). Pure, so the nesting is unit-asserted
/// without a cluster.
///
/// A claim-scoped run must NOT fall back to the top-level `resolved`: on a
/// fanned-out populator that value belongs to no claim in particular (it is the
/// legacy single-claim pin, or a sibling's), and reading it would hand this
/// claim another PVC's snapshot — the exact #443 hazard, one layer up.
fn resolved_at(
    status: Option<&serde_json::Value>,
    claim_key: Option<&str>,
) -> Option<serde_json::Value> {
    let status = status?;
    match claim_key {
        None => status.get("resolved").cloned(),
        Some(key) => status
            .get("claims")
            .and_then(|c| c.get(key))
            .and_then(|c| c.get("resolved"))
            .cloned(),
    }
}

/// The resolved-only merge-patch body, top-level or claim-scoped (#443). Pure.
fn pin_resolved_body(resolved: &ResolvedRestore, claim_key: Option<&str>) -> serde_json::Value {
    match claim_key {
        None => serde_json::json!({ "status": { "resolved": resolved } }),
        Some(key) => {
            serde_json::json!({ "status": { "claims": { key: { "resolved": resolved } } } })
        }
    }
}

/// Split `group/version` (or bare `version`) into `(group, version)`.
pub fn split_api_version(api_version: &str) -> (String, String) {
    match api_version.split_once('/') {
        Some((g, v)) => (g.to_string(), v.to_string()),
        None => (String::new(), api_version.to_string()),
    }
}

#[cfg(test)]
mod tests;
