//! `Snapshot` run vocabulary: preflight and staging deadlines, the source
//! PVC gate, pinning, CSI source staging, mover security context, hooks,
//! scratch storage, extra kopia args, and schedule resolution.

// Sibling constants, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// `reason` when a backup is held in `Pending` (then `Failed` after the timeout)
/// because a `SnapshotPolicy.spec.preflight` check is not satisfied. The backup
/// never launches until every preflight check passes.
pub const PREFLIGHT_FAILED_REASON: &str = "PreflightFailed";
/// `reason` when a preflight-gated backup is held in `Pending` because the
/// `Maintenance` informer cache has not finished its initial sync yet (so
/// maintenance recency can't be trusted). Surfaced so a never-syncing informer
/// (e.g. missing RBAC on `Maintenance`) is diagnosable instead of a silent stall.
pub const PREFLIGHT_WAITING_REASON: &str = "WaitingForPreflightData";
/// Default `spec.preflight.timeout` when unset: how long a `Snapshot` is held in
/// `Pending` while a preflight check is unsatisfied before it transitions to
/// `Failed`. Bounded so scheduled backups don't pile up `Pending` CRs.
pub const DEFAULT_PREFLIGHT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// Default `spec.staging.timeout` when unset: how long a staged `VolumeSnapshot`
/// may take to become `readyToUse` (from its creation) before the backup is
/// failed. Bounded so a broken CSI driver can't hold a `Snapshot` `Pending`
/// forever and silently starve a `concurrencyPolicy: Forbid` schedule; a
/// transient `status.error` during the wait never fails staging on its own.
pub const DEFAULT_STAGING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Default deadline for a backup parked on a missing DIRECT source PVC
/// ([`SOURCE_PVC_AVAILABLE_CONDITION`] = `False`): how long a `Snapshot` is
/// held `Pending` (re-probed on the structural 300s cadence) from the gate
/// condition's `lastTransitionTime` before it transitions to terminal
/// `Failed`. Bounded so a `concurrencyPolicy: Forbid` schedule is released and
/// `failedJobsHistoryLimit` can prune the row — each new schedule slot then
/// re-probes the PVC live (CronJob semantics). Overridable via
/// [`crate::config::SOURCE_PVC_DEADLINE_ENV`] (`0` = park indefinitely).
pub const DEFAULT_SOURCE_PVC_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(30 * 60);
/// `reason` for [`SOURCE_PVC_AVAILABLE_CONDITION`] = `True`: the source PVC
/// resolved on a later launch attempt (the clear-side counterpart of
/// [`SOURCE_PVC_MISSING_REASON`]; controller-internal remediation copy, like
/// [`FANOUT_WITHIN_CAP_REASON`]). Written ONLY when the condition already
/// exists — the healthy wire never grows the condition.
pub const SOURCE_PVC_FOUND_REASON: &str = "SourcePvcFound";
/// Event `action` (remediation hint) for [`SOURCE_PVC_MISSING_REASON`]:
/// recreate the named PVC, or update the policy's `spec.sources`.
pub const RECREATE_SOURCE_PVC_ACTION: &str = "RecreateSourcePvcOrUpdateSources";

/// In-container mount path for an inline-NFS backup *source* whose server-side
/// export is the NFSv4 pseudo-root (`/`). The export's server path and the
/// container mount path are independent; reusing `/` as the mount path would
/// mount the volume over the container rootfs and the pod fails to start
/// (`error mounting ... to rootfs at "/": mountpoint ... is on the top of
/// rootfs`). kopia snapshots whatever is mounted here.
pub const NFS_SOURCE_MOUNT_PATH: &str = "/nfs";

/// `Snapshot` condition tracking kopia-side pin reconciliation (ADR-0005 §13(c)).
/// `True`/`False` mirrors `status.pinned` once a SnapshotPin mover Job ran;
/// `Unknown` with reason `PinJobRunning` while one is in flight. Named for the
/// state (like `Ready`/`LeaseOwned`). Doubles as the durable "a pin mover was
/// ever spawned" marker that gates the per-reconcile pin-Job lookup — never
/// remove it once set.
pub const PINNED_CONDITION: &str = "Pinned";
/// `reason` for [`PINNED_CONDITION`] = `False`: the SnapshotPin mover Job failed.
pub const PIN_JOB_FAILED_REASON: &str = "PinJobFailed";
/// Annotation stamped on a `{name}-pin` mover Job recording the pin state it
/// was spawned to APPLY (`"true"` = pin, `"false"` = unpin). The reconciler
/// consumes a terminal pin Job by this direction — never by the currently
/// desired `spec.pin` — so a stale Job can't satisfy the opposite toggle and a
/// pin that completed after a mid-flight spec flip is still recorded.
pub const PIN_TARGET_ANNOTATION: &str = "kopiur.home-operations.com/pin-target";

/// `Snapshot` condition for CSI source staging (`copyMethod: Snapshot`/`Clone`,
/// ADR §3.3): `True` once the staged VolumeSnapshot/PVC is ready for the mover;
/// `False` while waiting (reason [`STAGING_WAITING_REASON`]) or on a preflight
/// failure (the `io::staging::REASON_*` tokens: stack/class missing, snapshot error).
pub const SOURCE_STAGED_CONDITION: &str = "SourceStaged";
/// `reason` for [`SOURCE_STAGED_CONDITION`] = `True`.
pub const SOURCE_STAGED_REASON: &str = "SourceStaged";
/// `reason` for [`SOURCE_STAGED_CONDITION`] = `False` while the VolumeSnapshot is
/// still becoming `readyToUse` (a transient, requeued wait — not a failure).
pub const STAGING_WAITING_REASON: &str = "WaitingForVolumeSnapshot";

/// Condition reason: waiting for the shared `VolumeGroupSnapshot` to become
/// `readyToUse` (`groupBy: VolumeGroupSnapshot`).
pub const GROUP_STAGING_WAITING_REASON: &str = "WaitingForVolumeGroupSnapshot";
/// Condition reason: the shared `VolumeGroupSnapshot` was still reporting an
/// error when the staging deadline passed. Never produced on first sight of an
/// error — snapshot-controller errors are transient until proven persistent.
pub const REASON_VGS_FAILED: &str = "VolumeGroupSnapshotFailed";
/// Condition reason: the shared `VolumeGroupSnapshot` did not become
/// `readyToUse` within the staging deadline and reported no error.
pub const REASON_GROUP_STAGING_TIMEOUT: &str = "GroupStagingTimedOut";
/// Condition reason: the group became `readyToUse` but captured no member for
/// THIS Snapshot's PVC — the PVC's labels most likely stopped matching the
/// selector between expansion and capture (the snapshot-controller re-evaluates
/// the selector at create time), or the driver excluded it from the group.
pub const REASON_GROUP_MEMBER_MISSING: &str = "GroupMemberMissing";
/// Condition reason: no usable `VolumeGroupSnapshotClass` for the source driver.
pub const REASON_NO_GROUP_CLASS: &str = "NoVolumeGroupSnapshotClass";
/// `reason` for [`SOURCE_STAGED_CONDITION`] = `False` while the staged PVC (on an
/// `Immediate`-binding StorageClass) is still binding — the CSI restore/clone from
/// the source is provisioning. A transient, requeued wait bounded by the staging
/// deadline; the terminal counterpart is `io::staging::REASON_STAGED_PVC_BIND_TIMEOUT`.
pub const STAGED_PVC_BINDING_REASON: &str = "WaitingForStagedPvcBind";
/// Event `action` (remediation hint) for a staging preflight failure: install the
/// CSI snapshot stack / VolumeSnapshotClass, or set `copyMethod: Direct`.
pub const FIX_SNAPSHOT_STACK_ACTION: &str = "InstallSnapshotStackOrUseDirect";
/// Event `action` (remediation hint) for a backup its repository's
/// `execution.mode: Central` cannot serve: fix the recipe or the cluster
/// prerequisites, or drop `execution` from the ClusterRepository.
pub const FIX_CENTRAL_EXECUTION_ACTION: &str = "FixCentralExecutionOrRunInNamespace";
/// `Snapshot` condition reporting whether the mover's resolved securityContext can read
/// the backup **source** PVC (a securityContext-only heuristic; the mover's runtime
/// readability preflight is the authoritative check). `True` = provably compatible (root
/// mover / exact-UID match); `Unknown` = undecidable from the spec (the common case);
/// `False` = a near-certain mismatch (carries the advisory remedy). Warn-only; never blocks.
pub const SECURITY_CONTEXT_COMPATIBLE_CONDITION: &str = "SecurityContextCompatible";
/// `reason` for [`SECURITY_CONTEXT_COMPATIBLE_CONDITION`] = `True` (the positive confirmation
/// — the only state the reconcile heuristic ever sets).
pub const SECURITY_CONTEXT_COMPATIBLE_REASON: &str = "SecurityContextCompatible";
/// `reason`/Event reason for [`SECURITY_CONTEXT_COMPATIBLE_CONDITION`] = `False` when a backup
/// COMPLETED but kopia (under an ignore-file-errors policy) excluded unreadable source entries
/// — the *certain*, post-run signal that the snapshot is incomplete (`status.stats.filesFailed`).
/// This is the only thing that ever sets the condition `False`.
pub const SNAPSHOT_INCOMPLETE_REASON: &str = "SnapshotIncompleteUnreadableEntries";
/// Event `action` (remediation hint) for a likely securityContext mismatch: match the
/// mover to the workload via `inheritSecurityContextFrom.pvcConsumer` or a matching UID.
pub const MATCH_WORKLOAD_SECURITY_CONTEXT_ACTION: &str = "MatchWorkloadSecurityContext";
/// Condition reporting what `mover.inheritSecurityContextFrom` actually achieved this run.
/// Reported ONLY when inheritance did something other than plainly work, so it is a
/// standing "look here" signal rather than routine noise:
///
/// - [`INHERIT_FALLBACK_REASON`] — no workload pod resolved; the recipe's explicit context
///   stood in for it.
/// - [`INHERIT_PINNED_NO_UID_REASON`] — a pod resolved but pins no identity to copy, so
///   inheriting was a no-op and the mover runs as its own image's UID.
/// - [`INHERIT_OVERRIDDEN_REASON`] — an explicit `runAsUser` displaced the inherited one, so
///   inheritance is not tracking the workload for that field.
///
/// On a `Restore` with `inheritSecurityContextFrom.snapshot` (recorded-identity inherit)
/// the SAME condition reports positively too — provable provenance is that mode's value:
///
/// - [`RECORDED_APPLIED_REASON`] — `True`; the backup's recorded identity was applied
///   (message names the Snapshot, the recorded uid, and the provenance).
/// - [`RECORDED_PINNED_NO_UID_REASON`] — `False`; the record pins nothing beyond the
///   hardened baseline, so inheriting it was a provable no-op.
/// - [`MISSING_RECORDED_IDENTITY_REASON`] — `False`; no recorded identity is resolvable
///   yet (missing CR / no `status.recorded` / catalog scan pending) — a slow-requeued hold.
///
/// Distinct from [`SECURITY_CONTEXT_COMPATIBLE_CONDITION`], which is about whether the mover
/// can *read the source*; this is about whether *inheritance did what you asked*.
pub const SECURITY_CONTEXT_INHERITED_CONDITION: &str = "SecurityContextInherited";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `False` when inheritance could not
/// resolve a workload pod and the recipe's explicit context stood in for it.
pub const INHERIT_FALLBACK_REASON: &str = "InheritFallback";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `False` when the resolved workload
/// pins no `runAsUser`/`runAsGroup`/`fsGroup`/`supplementalGroups` — its identity comes from
/// its image, which is invisible in the pod spec, so inheriting copied nothing usable.
pub const INHERIT_PINNED_NO_UID_REASON: &str = "InheritPinnedNoUid";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `False` when an explicit
/// `mover.securityContext.runAsUser` displaced the UID inheritance resolved. Explicit wins by
/// design; this exists so that choice can never be a *silent* no-op — without it a recipe
/// written as a "fallback" would pin the mover forever with no signal when the workload moves.
pub const INHERIT_OVERRIDDEN_REASON: &str = "InheritOverridden";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `True`: inheritance resolved a
/// workload and its values survived every higher merge layer.
///
/// The healthy state is a real, written verdict rather than "write nothing", so that a stale
/// `False` from a previous reconcile is CLEARED once the user fixes the recipe. Conditions are
/// sticky: an arm that returns without writing leaves the old warning contradicting reality
/// forever (the reason [`MOVER_PERMITTED_CONDITION`] needs an explicit clear-the-stale-False
/// block).
pub const INHERIT_APPLIED_REASON: &str = "InheritApplied";
/// Event `action` (remediation hint) for the inherit-pinned-no-uid case.
pub const PIN_WORKLOAD_RUN_AS_USER_ACTION: &str = "PinWorkloadRunAsUser";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `False` on a `Restore` whose
/// `inheritSecurityContextFrom.snapshot` cannot resolve a recorded identity yet: the
/// referenced `Snapshot` CR is missing, carries no `status.recorded` (pre-feature or
/// foreign backup), or no CR matching the source identity exists (catalog scan pending).
/// Permanent-shaped: the hold requeues on the slow structural cadence, and clears when the
/// scan lands/backfills or the spec pins an explicit context.
pub const MISSING_RECORDED_IDENTITY_REASON: &str = "MissingRecordedIdentity";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `False` on a `Restore` when the
/// backup's recorded metadata pins nothing beyond the mover's own hardened baseline (no
/// uid, no gid, fsGroup absent or the hardened 65532) — the restore counterpart of
/// [`INHERIT_PINNED_NO_UID_REASON`]: inheriting the record is a provable no-op and the
/// mover runs as its image's uid.
pub const RECORDED_PINNED_NO_UID_REASON: &str = "RecordedPinnedNoUid";
/// `reason` for [`SECURITY_CONTEXT_INHERITED_CONDITION`] = `True` on a `Restore`: the
/// identity recorded on the backup (`Snapshot.status.recorded`) was applied to the restore
/// mover. The message always names the Snapshot, the recorded uid, and the provenance
/// (`src`) — only `src: inherited` may claim the identity tracked the workload, and a
/// recorded ROOT uid is named explicitly so a forged tag stays auditable (§3.4).
pub const RECORDED_APPLIED_REASON: &str = "RecordedApplied";
/// Event `action` (remediation hint) when recorded-identity inherit cannot proceed or
/// contributed nothing: pin `mover.securityContext` explicitly (or drop the inherit).
pub const SET_EXPLICIT_MOVER_CONTEXT_ACTION: &str = "SetExplicitMoverSecurityContext";
/// Event `action` (remediation hint) for the `SecurityContextResolved=False` hold
/// ([`kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON`], #464): a live-pod
/// inherit resolved nothing and no fallback identity is pinned. Names BOTH ways
/// out, because which one applies is the user's call — bring the workload back up
/// (or fix the selector), or pin `mover.securityContext.runAsUser` so the run
/// proceeds on an explicit identity while the workload is down.
pub const SCALE_WORKLOAD_OR_PIN_MOVER_UID_ACTION: &str = "ScaleWorkloadOrPinMoverRunAsUser";
/// `Restore` condition reporting whether the *future* consumer of the restore target PVC
/// will be able to read what the mover writes (a securityContext-only heuristic; no runtime
/// layer exists for restore since the consumer may not exist yet). Same tri-state semantics
/// as [`SECURITY_CONTEXT_COMPATIBLE_CONDITION`]; warn-only.
pub const RESTORE_SECURITY_CONTEXT_COMPATIBLE_CONDITION: &str = "RestoreSecurityContextCompatible";
/// `Snapshot` condition for `spec.hooks` execution (ADR §4.8) — `False` carries
/// the failing hook's index, form, and actionable cause.
pub const HOOKS_SUCCEEDED_CONDITION: &str = "HooksSucceeded";
/// Event `action` (remediation hint) for an aborting hook failure.
pub const FIX_HOOK_ACTION: &str = "FixHookOrSetContinueOnFailure";
/// Event reason (#829): a run launched with `afterSnapshot` hooks ended after
/// the policy lost them (edited or deleted mid-run), so none ran.
pub const POST_HOOKS_ABANDONED_REASON: &str = "PostHooksAbandoned";
/// Event `action` for [`POST_HOOKS_ABANDONED_REASON`]: the run's
/// `beforeSnapshot` hooks may have left a workload quiesced.
pub const CHECK_QUIESCED_WORKLOAD_ACTION: &str = "CheckForQuiescedWorkload";

/// `SnapshotPolicy` warn-only condition: the deep-verify scratch `storageClassName`
/// (set on `verification.deep` or inherited from `moverDefaults.scratch`) is a silent
/// no-op because no effective `capacity` is set — an `emptyDir` has no StorageClass.
/// `True` = ignored, `False` = honored (the default consistent state). Deep verify
/// still runs (on an `emptyDir`), so this never blocks.
pub const SCRATCH_STORAGE_CLASS_IGNORED_CONDITION: &str = "ScratchStorageClassIgnored";
/// `reason`/Event reason for [`SCRATCH_STORAGE_CLASS_IGNORED_CONDITION`] = `True`.
pub const SCRATCH_STORAGE_CLASS_IGNORED_REASON: &str = "StorageClassIgnored";
/// `reason` for [`SCRATCH_STORAGE_CLASS_IGNORED_CONDITION`] = `False`.
pub const SCRATCH_STORAGE_CLASS_HONORED_REASON: &str = "StorageClassHonored";
/// Event `action` (remediation hint) for the scratch storage-class no-op: set a
/// capacity so a sized PVC is provisioned.
pub const SET_SCRATCH_CAPACITY_ACTION: &str = "SetScratchCapacity";

/// `SnapshotPolicy` warn-only condition (#708): the legacy `spec.extraArgs` carries
/// a `kopia policy set` flag the kopia flag table refuses (Kopiur models, owns or
/// forbids it). Admission refuses such a list on the next edit; a STORED policy
/// carrying one keeps backing up exactly as before (the mover still passes the
/// list), so this only reports it. `True` = refused args present; `False` once
/// they are removed. Never blocks.
pub const UNSUPPORTED_KOPIA_ARGS_CONDITION: &str = "UnsupportedKopiaArgs";
/// `reason`/Event reason for [`UNSUPPORTED_KOPIA_ARGS_CONDITION`] = `True`.
pub const UNSUPPORTED_KOPIA_ARGS_REASON: &str = "ExtraArgsRefused";
/// `reason` for [`UNSUPPORTED_KOPIA_ARGS_CONDITION`] = `False`.
pub const KOPIA_ARGS_SUPPORTED_REASON: &str = "ExtraArgsSupported";
/// Event `action` (remediation hint) for refused legacy `extraArgs`.
pub const FIX_EXTRA_ARGS_ACTION: &str = "FixExtraArgs";
/// `action` for a `PermissionDenied` failure: make the repository path/PVC
/// writable by the operator's UID.
pub const CHECK_PERMISSIONS_ACTION: &str = "CheckPermissions";
/// `action` for any other backend failure: check the backend configuration.
pub const CHECK_BACKEND_ACTION: &str = "CheckBackend";
/// `action` for a deadline-killed bootstrap/probe Job (issue #414): raise
/// `spec.bootstrap.failurePolicy.activeDeadlineSeconds` (and let maintenance
/// compact indexes so the connect gets faster).
pub const RAISE_BOOTSTRAP_DEADLINE_ACTION: &str = "RaiseBootstrapDeadline";

/// `SnapshotSchedule` warn-only condition: the schedule inherits its cron timezone
/// from its target policies' repository `scheduleDefaults.timezone`, but the matched
/// policies' repositories **disagree** on the zone, so the controller fell back to
/// UTC. `True` = ambiguous (UTC in effect), `False` = resolved unambiguously (the
/// default consistent state). Never blocks scheduling — it recommends setting an
/// explicit `spec.schedule.timezone`.
pub const SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION: &str = "TimezoneDefaultAmbiguous";
/// `reason` for [`SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION`] = `True`.
pub const SCHEDULE_TIMEZONE_AMBIGUOUS_REASON: &str = "RepositoryDefaultsDisagree";
/// `reason` for [`SCHEDULE_TIMEZONE_AMBIGUOUS_CONDITION`] = `False`.
pub const SCHEDULE_TIMEZONE_RESOLVED_REASON: &str = "TimezoneResolved";

// `SCHEDULE_FANOUT_CAPPED_CONDITION` / `FANOUT_TOO_LARGE_REASON` moved to
// `kopiur_api::consts` (re-exported above): the M10 gates/doctor checklist
// promoted the fan-out cap into `kopiur_api::gates::SCHEDULE_FANOUT_CAPPED_GATE`,
// so both sides of the doctor contract read one row. The clear-side reason stays
// controller-internal (remediation copy, like `Settled`).
/// `reason` for [`SCHEDULE_FANOUT_CAPPED_CONDITION`] = `False`.
pub const FANOUT_WITHIN_CAP_REASON: &str = "FanoutWithinCap";

/// `Normal` Event reason on a `SnapshotPolicy`: a `spec.trigger.manual` token
/// started its run (its first `Snapshot`s were created). Once per token.
pub const TRIGGERED_RUN_STARTED_REASON: &str = "TriggeredRunStarted";
/// `action` for [`TRIGGERED_RUN_STARTED_REASON`]: follow `status.trigger`.
pub const TRACK_TRIGGERED_RUN_ACTION: &str = "TrackTriggeredRun";
/// `action` for the `TriggeredRunFailed` Warning Event: a failed trigger is
/// final for its token, so the retry is a new `spec.trigger.manual` value.
pub const CHANGE_TRIGGER_TOKEN_ACTION: &str = "ChangeTriggerToken";
