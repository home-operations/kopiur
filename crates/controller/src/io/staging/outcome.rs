//! What staging resolves to: the staged source a mover mounts, the
//! [`StagingOutcome`] the reconciler maps to status, and its condition reasons.

/// The staged source the mover should mount instead of the live PVC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSource {
    /// Name of the staged PVC (mounted in place of the live source).
    pub pvc_name: String,
    /// Name of the `VolumeSnapshot` backing the stage (`Snapshot` mode; `None` for `Clone`).
    ///
    /// Under `groupBy: VolumeGroupSnapshot` this is the member snapshot the
    /// shared group produced for THIS PVC — resolved by
    /// `group_staging::map_group_members`, never guessed.
    pub volume_snapshot_name: Option<String>,
    /// Name of the shared `VolumeGroupSnapshot` this member staged from, when
    /// the policy asked for a consistency group. Recorded to status so the
    /// group is observable — it has no ownerReferences, so this is how an
    /// operator (and `kubectl kopiur doctor`) can tell which capture a backup
    /// came from.
    pub volume_group_snapshot_name: Option<String>,
    /// The resolved capture method (`Snapshot`/`Clone`) — recorded to status.
    pub copy_method: &'static str,
    /// StorageClass actually written to the staged PVC's spec — the
    /// `spec.staging.storageClassName` override when set, else the source PVC's
    /// class. Recorded to status so a shallow-clone setup is observable.
    pub storage_class_name: Option<String>,
    /// The resolved staging timeout in seconds (`0` = wait indefinitely), pinned
    /// to status so the running-Job staged-PVC bind watchdog never re-resolves a
    /// policy that may have been edited or deleted mid-run.
    pub staging_timeout_seconds: i64,
}

/// What [`resolve_staging`](super::resolve_staging) decided. The reconciler maps this to status/conditions/
/// events — this module performs **no** status side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagingOutcome {
    /// No staging — `Direct`, an NFS source, or a multi-PVC selector. Mount the live source.
    NotApplicable,
    /// The stage is provisioned and ready; mount [`StagedSource::pvc_name`].
    Ready(StagedSource),
    /// The stage is not usable yet — requeue (transient). Two waits share this
    /// variant, distinguished by `reason` (both `SourceStaged=False` / `Pending`):
    /// the VolumeSnapshot becoming `readyToUse`
    /// ([`crate::consts::STAGING_WAITING_REASON`]) and the staged PVC binding on an
    /// `Immediate` StorageClass ([`crate::consts::STAGED_PVC_BINDING_REASON`]). A
    /// `status.error` on the VolumeSnapshot lands HERE (not `Failed`) while the
    /// staging deadline has not passed: external-snapshotter sets it transiently
    /// (e.g. a benign 409-conflict retry) and clears it on the next successful
    /// sync, so first sight is never fatal.
    Waiting {
        /// kstatus condition reason (a stable PascalCase token) naming WHICH wait.
        reason: &'static str,
        /// Deterministic-per-object message (embeds the fixed deadline, never
        /// `now()`), so steady-state reconciles don't churn status.
        message: String,
    },
    /// The stage cannot be produced (no snapshot stack / no class / source not
    /// CSI-provisioned / the VolumeSnapshot missed the staging deadline). The reconciler
    /// fails the Snapshot with this `reason` + actionable `message`. **Terminal** for
    /// the Snapshot CR: `Failed` phase → `RunDecision::TerminalFailed` →
    /// `Action::await_change()` — a NEW Snapshot (e.g. the next scheduled run) is how a
    /// retry happens, so the bar for producing this variant is deliberately high.
    Failed {
        /// kstatus condition reason (a stable PascalCase token).
        reason: &'static str,
        /// Actionable what/why/fix message.
        message: String,
    },
}

/// Condition reason: the CSI snapshot stack (snapshot-controller / CRDs) is absent.
pub const REASON_STACK_MISSING: &str = "SnapshotStackMissing";
/// Condition reason: no usable `VolumeSnapshotClass` for the source's driver.
pub const REASON_NO_CLASS: &str = "NoVolumeSnapshotClass";
/// Condition reason: the created `VolumeSnapshot` was still reporting an error when
/// the staging deadline (`spec.staging.timeout`) passed. Never produced on first
/// sight of an error — external-snapshotter errors are transient until proven
/// persistent.
pub const REASON_VS_FAILED: &str = "VolumeSnapshotFailed";
/// Condition reason: the created `VolumeSnapshot` did not become `readyToUse` within
/// the staging deadline (`spec.staging.timeout`) and reported no error — the CSI
/// driver / snapshot-controller is stuck or very slow.
pub const REASON_STAGING_TIMEOUT: &str = "StagingTimedOut";
/// Condition reason: the source PVC isn't CSI-provisioned (no StorageClass), so it
/// can't be snapshotted/cloned.
pub const REASON_SOURCE_NOT_CSI: &str = "SourceNotCSIProvisioned";
/// Condition reason: `spec.staging.storageClassName` names a StorageClass that does
/// not exist.
pub const REASON_STAGED_CLASS_NOT_FOUND: &str = "StagedClassNotFound";
/// Condition reason: the source PVC has no StorageClass (a statically-provisioned CSI
/// volume) and no override is set, and Kopiur could not pick a StorageClass of the
/// source's CSI driver for the staged PVC — none exists, or several do and none is the
/// cluster default. Without a class the staged PVC could only bind to a pre-existing
/// PV, so it would sit `Pending` until the bind deadline.
pub const REASON_NO_STAGED_CLASS: &str = "NoStagedStorageClass";
/// Condition reason: `spec.staging.storageClassName` names a StorageClass whose
/// provisioner differs from the source PVC's CSI driver — a VolumeSnapshot restore /
/// volume clone can only be provisioned by the source's own driver, so the staged
/// PVC would never bind. Caught up front instead of as an opaque bind timeout.
pub const REASON_STAGED_CLASS_MISMATCH: &str = "StagedClassMismatch";
/// Condition reason: the staged PVC did not reach `Bound` within the staging
/// deadline (`spec.staging.timeout`) — the CSI restore/clone from the source is
/// still provisioning (e.g. a CephFS full subvolume clone of a small-file-heavy
/// volume) or the class cannot provision it at all. Pre-fix, this window fell
/// under the generic 300 s wedged-pod deadline, whose cleanup deleted the
/// VolumeSnapshot while the restore was still consuming it (the forgejo/CephFS
/// hourly hard-fail).
pub const REASON_STAGED_PVC_BIND_TIMEOUT: &str = "StagedPvcBindTimeout";
/// Condition reason: the staged PVC reports phase `Lost` — its bound
/// PersistentVolume disappeared. Terminal immediately (no point waiting out the
/// bind deadline; the stage can never become usable).
pub const REASON_STAGED_PVC_LOST: &str = "StagedPvcLost";
