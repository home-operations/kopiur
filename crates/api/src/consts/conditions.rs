//! Standard, repository-level and run-outcome condition types (kstatus
//! `Ready`/`Reconciling`/`Stalled`, maintenance coverage, index-blob health, the
//! mass-deletion hold, `LastRunSucceeded` and its reasons).

/// kstatus-compliant standard condition types (ADR-0005 §2) so `kubectl wait
/// --for=condition=Ready` and Flux/Argo health checks work natively against every
/// reconciled kopiur CRD.
/// The headline readiness condition.
pub const READY_CONDITION: &str = "Ready";
/// Set `True` while a reconcile is making progress toward Ready.
pub const RECONCILING_CONDITION: &str = "Reconciling";
/// Set `True` when the resource is stuck and won't progress without intervention
/// (mapped from a terminal `ErrorClass::Terminal` failure).
pub const STALLED_CONDITION: &str = "Stalled";

/// Populator `Restore` condition: `True` while no PVC names it in
/// `spec.dataSourceRef`, which is a normal state it can stay in for good;
/// `False` once at least one does. Absent on a direct restore. Wire-visible:
/// `kubectl kopiur doctor` reads it to tell a parked restore from a stuck one.
pub const AWAITING_CLAIM_CONDITION: &str = "AwaitingClaim";

/// `Repository`/`ClusterRepository` condition recording whether a `Maintenance`
/// covers it (ADR §3.7). Wire-visible: GitOps health checks and the kubectl
/// plugin's `status` read it.
pub const MAINTENANCE_CONFIGURED_CONDITION: &str = "MaintenanceConfigured";
/// `reason` for [`MAINTENANCE_CONFIGURED_CONDITION`] = `False` on a repository behind a
/// kopia server: whoever runs the server runs its maintenance, and Kopiur cannot see
/// whether that happens. Nothing here needs fixing, so a front end must not report it
/// as a problem.
pub const MAINTENANCE_MANAGED_BY_SERVER_REASON: &str = "ManagedByServer";

/// `Repository`/`ClusterRepository` condition reporting content-index-blob
/// health (ADR-0005 §13). `True` = healthy (count under threshold); `False`
/// with reason `TooManyIndexBlobs` = the index is growing unbounded because
/// maintenance isn't compacting. NON-BLOCKING: the repository stays `Ready` and
/// GitOps health gates are not tripped — it's a degradation warning, not an
/// outage. Wire-visible (the kubectl plugin's `status` reads it).
pub const INDEX_BLOB_HEALTH_CONDITION: &str = "IndexBlobHealth";

/// `Repository`/`ClusterRepository` condition: pending external destructive
/// deletions for this repository are at/above the breaker threshold and held.
pub const MASS_DELETION_HELD_CONDITION: &str = "MassDeletionHeld";

/// `reason` for [`MASS_DELETION_HELD_CONDITION`] = `True` on a
/// `Repository`/`ClusterRepository`: pending external destructive deletions for
/// this repository are at/above its breaker threshold.
pub const MASS_DELETION_THRESHOLD_EXCEEDED_REASON: &str = "ThresholdExceeded";

/// Condition reporting how the latest completed run of a `SnapshotSchedule`,
/// `SnapshotPolicy` or `Maintenance` turned out. Always written, whatever
/// `spec.readiness.mode` says: `True` (reason [`RUN_SUCCEEDED_REASON`]) when it
/// succeeded (a no-change run counts), `False` ([`RUN_FAILED_REASON`]) when it
/// failed, `Unknown` ([`NO_COMPLETED_RUN_REASON`]) before any run completes.
/// Under `readiness.mode: RunOutcome` it is also folded into `Ready`.
pub const LAST_RUN_SUCCEEDED_CONDITION: &str = "LastRunSucceeded";
/// `reason` for [`LAST_RUN_SUCCEEDED_CONDITION`] = `True`.
pub const RUN_SUCCEEDED_REASON: &str = "RunSucceeded";
/// `reason` for [`LAST_RUN_SUCCEEDED_CONDITION`] = `False`.
pub const RUN_FAILED_REASON: &str = "RunFailed";
/// `reason` for [`LAST_RUN_SUCCEEDED_CONDITION`] = `Unknown`: no run has
/// completed yet.
pub const NO_COMPLETED_RUN_REASON: &str = "NoCompletedRun";
/// `reason` for [`LAST_RUN_SUCCEEDED_CONDITION`] = `Unknown` when the recorded
/// verdict is a value this build cannot interpret (written by a newer kopiur).
/// Distinct from [`NO_COMPLETED_RUN_REASON`]: a run DID complete, this build
/// just can't read how.
pub const UNRECOGNIZED_VERDICT_REASON: &str = "UnrecognizedVerdict";

/// `Ready`=`False` / `Stalled` reason under `readiness.mode: RunOutcome`: the
/// latest runs failed `failureThreshold` times in a row.
pub const LAST_RUN_FAILED_READY_REASON: &str = "LastRunFailed";
/// `Ready`=`False` / `Reconciling` reason under `readiness.mode: RunOutcome`:
/// a `spec.trigger.manual` token's run is pending or in flight.
pub const TRIGGERED_RUN_IN_PROGRESS_REASON: &str = "TriggeredRunInProgress";
/// `Ready`=`False` / `Stalled` reason under `readiness.mode: RunOutcome`: the
/// current `spec.trigger.manual` token's run failed (change the token to retry).
pub const TRIGGERED_RUN_FAILED_REASON: &str = "TriggeredRunFailed";
/// `status.trigger.reason` while a token waits because the policy matches no
/// sources (`spec.trigger.onNoSources`).
pub const NO_SOURCES_MATCHED_REASON: &str = "NoSourcesMatched";
/// `status.trigger.reason` while a cell's trigger run waits for an in-flight run
/// of that cell to finish (`spec.trigger.concurrency: Wait`).
pub const TRIGGER_WAITING_FOR_IN_FLIGHT_REASON: &str = "WaitingForInFlightRun";
/// `status.trigger.reason` while a token waits because the policy itself cannot
/// run yet: it is suspended, or one of its repositories is not ready (or is
/// suspended). The policy's own `Ready` condition names which.
pub const TRIGGER_WAITING_FOR_POLICY_REASON: &str = "WaitingForPolicy";
/// `status.trigger.reason` of a token refused `Failed` because the policy's
/// sources could not be expanded into Snapshots — a permanent spec problem
/// (e.g. two matched PVCs resolving to the same kopia source path). Nothing was
/// created; fix the sources, then set a new token.
pub const TRIGGER_SOURCES_INVALID_REASON: &str = "SourcesInvalid";

/// `Repository`/`ClusterRepository` condition recording whether the web-UI
/// server objects that kopiur 0.11.6 and earlier left under names no longer
/// used (#887) are gone. Present only on a repository that had such objects
/// and could not delete them at once: `False` carries what is left and how to
/// remove it.
///
/// Here, not controller-side, so `kubectl kopiur` and the console read the
/// same string the operator writes. Deliberately NOT a structural gate
/// ([`crate::gates`]): it holds no backup, restore or maintenance. What it
/// holds is CLEANUP (a server teardown, a `ClusterRepository`'s deletion
/// finalizer), and the operator also publishes it as a Warning Event and
/// returns it as the reconcile's error.
pub const LEGACY_SERVER_OBJECTS_REAPED_CONDITION: &str = "LegacyServerObjectsReaped";
/// `reason` for [`LEGACY_SERVER_OBJECTS_REAPED_CONDITION`] = `False`.
pub const LEGACY_SERVER_REAP_FAILED_REASON: &str = "LegacyServerReapFailed";
/// `reason` for [`LEGACY_SERVER_OBJECTS_REAPED_CONDITION`] = `True`.
pub const LEGACY_SERVER_OBJECTS_REAPED_REASON: &str = "LegacyServerObjectsReaped";
