//! Deletion vocabulary: the policy-cascade finalizer and mass-deletion
//! protection.

// Sibling constants, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// Finalizer on a `SnapshotPolicy`, driving the deletion cascade onto its
/// `Snapshot` children (`spec.deletion.onPolicyDelete`,
/// [`crate::snapshot_policy::plan_policy_cascade`]) before the CR is removed.
/// Controller-only — the webhook never stamps it.
pub const POLICY_CLEANUP_FINALIZER: &str = "kopiur.home-operations.com/policy-cleanup";

// --- Mass-deletion protection (ADR: DeletionProtectionSpec) ----------------

/// [`OP_LABEL`] value for the mass-deletion batch-delete mover Job — several
/// `Snapshot`s' kopia manifests deleted in one Job (M2's `SnapshotDeleteBatch`
/// mover op). Mirrors the shape of [`OP_RESTORE_POPULATE`]; the existing
/// single-delete finalizer Job stamps its own value as a string literal today
/// rather than through a named const.
pub const OP_SNAPSHOT_DELETE_BATCH: &str = "snapshot-delete-batch";
/// Annotation on a batch-delete Job listing the comma-joined, SORTED
/// `Snapshot` UIDs it targets — the dispatcher's single source of truth for
/// "which Snapshots does this Job cover" (single-flight / no-overlap checks).
/// An annotation, not a label: an arbitrary-length UID list can exceed a
/// label-value's 63-char limit for anything but a tiny batch. Its size is bounded
/// by the batch itself (`crate::snapshot::MAX_BATCH_MEMBERS` × a 36-char UID ≈ 36
/// KiB at 1000), far under the 256 KiB per-object annotation limit.
pub const DELETE_MEMBERS_ANNOTATION: &str = "kopiur.home-operations.com/delete-members";
/// Label on a batch-delete Job carrying the target repository's hash
/// (`crate::snapshot::repo_label`), so the dispatcher can LIST live batch Jobs
/// for one repository (single-flight / concurrency-cap enforcement) without
/// listing every batch Job in the install scope.
pub const DELETE_REPO_LABEL: &str = "kopiur.home-operations.com/delete-repo";

/// Event reason on a `Snapshot` whose own deletion is held by the
/// mass-deletion breaker.
pub const SNAPSHOT_DELETION_HELD_REASON: &str = "SnapshotDeletionHeld";
/// Event reason when a `Snapshot` is retained by the schedule-deletion cascade
/// guard (`onScheduleDelete: Retain` with a gone/replaced owning
/// `SnapshotSchedule`).
pub const SNAPSHOT_RETAINED_ON_SCHEDULE_DELETE_REASON: &str = "SnapshotRetainedOnScheduleDelete";
/// Event reason when a `Snapshot` is retained by the policy-deletion cascade
/// (`pruned-by: policy-cascade`, stamped when the owning `SnapshotPolicy` is
/// gone and `onPolicyDelete: Retain`).
pub const SNAPSHOT_RETAINED_ON_POLICY_DELETE_REASON: &str = "SnapshotRetainedOnPolicyDelete";
/// Event reason when [`ALLOW_MASS_DELETION_ANNOTATION`]'s value fails to parse
/// as an RFC3339 timestamp — the ack is ignored (fail-safe) rather than
/// silently disarming the breaker.
pub const INVALID_MASS_DELETION_ACK_REASON: &str = "InvalidMassDeletionAck";

/// `reason` for [`MASS_DELETION_HELD_CONDITION`] = `False`: pending external
/// destructive deletions are below the breaker threshold (or the breaker is off).
pub const MASS_DELETION_BELOW_THRESHOLD_REASON: &str = "BelowThreshold";
/// `reason` stamped on a `Snapshot`'s [`DELETION_HELD_CONDITION`] = `False` when a
/// previously-held deletion proceeds because the wave was acknowledged (or the
/// breaker fell back below threshold).
pub const MASS_DELETION_ACKNOWLEDGED_REASON: &str = "Acknowledged";

/// Event `action` (remediation hint) for the mass-deletion breaker's Warning
/// events (`SnapshotDeletionHeld`, `MassDeletionHeld`, `InvalidMassDeletionAck`):
/// approve the wave via the `allow-mass-deletion` annotation.
pub const ACKNOWLEDGE_MASS_DELETION_ACTION: &str = "AcknowledgeMassDeletion";
/// Event `action` for `SnapshotRetainedOnScheduleDelete`: opt into cascading
/// deletes by setting the schedule's `spec.deletion.onScheduleDelete: Delete`.
pub const ENABLE_SCHEDULE_CASCADE_ACTION: &str = "EnableScheduleCascade";
/// Event `action` for `SnapshotRetainedOnPolicyDelete`: opt into cascading
/// deletes by setting the policy's `spec.deletion.onPolicyDelete: Delete`.
pub const ENABLE_POLICY_CASCADE_ACTION: &str = "EnablePolicyCascade";

/// Annotation (RFC 3339 time) on a PVC whose deletion is waiting for its CSI
/// detach: when the wait began. The deadline of the wait is counted from it
/// ([`DETACH_WAIT_WINDOW_SECS`]), so it survives a controller restart.
pub const DETACH_WAIT_STARTED_ANNOTATION: &str = "kopiur.home-operations.com/detach-wait-started";
/// How long the deletion of a PVC waits for the `VolumeAttachment` of its PV to
/// go. Past this, the PVC is deleted anyway and the CSI provisioner's own
/// retry is left to settle it.
pub const DETACH_WAIT_WINDOW_SECS: i64 = 120;

/// `reason` for `KopiaSnapshotDeleted` = `True`: nothing is left to delete on the kopia
/// server.
pub const KOPIA_SNAPSHOT_GONE_REASON: &str = "KopiaSnapshotGone";
/// `reason` for `KopiaSnapshotDeleted` = `Unknown`: the last attempt failed, and the next
/// one comes by itself.
pub const KOPIA_SNAPSHOT_DELETE_RETRY_REASON: &str = "DeleteFailed";
/// Event `action` for a deletion a kopia server leaves undecided: look on that server.
pub const CHECK_KOPIA_SERVER_ACTION: &str = "CheckKopiaServer";
