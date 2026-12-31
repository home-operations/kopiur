//! `Repository`/`ClusterRepository` vocabulary: adoption, managed
//! maintenance, bootstrap, reinitialize, seeding, and backend reachability.

// Sibling constants, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// Normal Event reason on a `SnapshotPolicy` when auto-adoption re-attached one
/// or more discovered snapshots into it (M6). The note names the count, the
/// resolved identity, that the rows are now GFS-governed, and both opt-outs.
pub const SNAPSHOTS_ADOPTED_REASON: &str = "SnapshotsAdopted";
/// Event `action` (guidance) for [`SNAPSHOTS_ADOPTED_REASON`]: how to opt out of
/// automatic adoption.
pub const REVIEW_ADOPTION_ACTION: &str = "ReviewAdoption";
/// Normal Event reason on a `SnapshotPolicy` when it stamped an on-demand
/// catalog-scan request ([`CATALOG_SCAN_REQUESTED_ANNOTATION`]) on its
/// repository so newly-recreated snapshots materialize for adoption (M6).
pub const ADOPTION_SCAN_REQUESTED_REASON: &str = "AdoptionScanRequested";
/// Event `action` (guidance) for [`ADOPTION_SCAN_REQUESTED_REASON`].
pub const AWAIT_CATALOG_SCAN_ACTION: &str = "AwaitCatalogScan";
/// Normal Event reason on a `SnapshotPolicy` when the retention-aware adoption
/// gate (adoption inv. 8) left identity-matching discovered snapshots
/// unadopted because `spec.retention` would immediately prune them under an
/// effective `deletionPolicy` of `Retain`/`Orphan`. Transition-gated: published
/// when the withheld count changes, not every pass.
pub const ADOPTION_SKIPPED_BY_RETENTION_REASON: &str = "AdoptionSkippedByRetention";
/// Event `action` (guidance) for [`ADOPTION_SKIPPED_BY_RETENTION_REASON`]: the
/// levers that change the outcome (retention width, deletionPolicy, pin, opt-out).
pub const REVIEW_RETENTION_ACTION: &str = "ReviewRetention";

/// `Ready=False` reason on a repository whose spec does not say how to reach it,
/// or contradicts the `status.uniqueId` it was set up with. The operator leaves
/// such a repository as it is until the spec is fixed.
pub const REPOSITORY_ACCESS_INVALID_REASON: &str = "RepositoryAccessInvalid";
/// `Ready=False` reason on a repository reached through a kopia server, which this
/// version cannot run against.
pub const KOPIA_SERVER_UNSUPPORTED_REASON: &str = "KopiaServerNotSupported";
/// `Ready=False` reason on a `Maintenance` or a replication naming a repository
/// behind a kopia server, which can never serve it.
pub const KOPIA_SERVER_REFUSED_REASON: &str = "KopiaServerNotAllowed";
/// Event `action` (guidance) for [`REPOSITORY_ACCESS_INVALID_REASON`] and
/// [`KOPIA_SERVER_UNSUPPORTED_REASON`].
pub const FIX_REPOSITORY_ACCESS_ACTION: &str = "FixRepositoryAccess";

/// Condition reason when a `Maintenance` (managed or external) covers the repo.
pub const MAINTENANCE_CONFIGURED_REASON: &str = "MaintenanceConfigured";
/// `action` for the maintenance-configuration check Event.
pub const CHECK_MAINTENANCE_ACTION: &str = "CheckMaintenance";
/// Condition reason when `spec.maintenance.enabled: false` and no external
/// `Maintenance` covers the repo — a deliberate opt-out, surfaced informationally
/// (no Warning event).
pub const MAINTENANCE_DISABLED_REASON: &str = "MaintenanceDisabled";
/// Event + condition reason when a `ClusterRepository`'s managed `Maintenance`
/// cannot be placed: neither `spec.maintenance.namespace` nor the operator
/// namespace (`KOPIUR_NAMESPACE`) is set. A real misconfiguration, so it warns.
pub const MAINTENANCE_NAMESPACE_UNRESOLVED_REASON: &str = "MaintenanceNamespaceUnresolved";
/// Event + condition reason when maintenance is ENABLED but the operator could not apply
/// its managed `Maintenance` (a failed server-side apply, or an un-buildable owner ref).
/// Distinct from [`MAINTENANCE_DISABLED_REASON`], which is a deliberate opt-out: reporting
/// a transient apply failure as "you disabled maintenance" pointed operators at entirely
/// the wrong knob (#231). Warns, and is retried on every reconcile.
pub const MAINTENANCE_APPLY_FAILED_REASON: &str = "MaintenanceApplyFailed";

/// Status condition `type` recording the outcome of an object-store repository
/// bootstrap Job (connect/create). `True` once the repository is reachable;
/// `False` carries the kopia error class + message so a failure is actionable.
pub const REPOSITORY_BOOTSTRAPPED_CONDITION: &str = "Bootstrapped";

/// `activeDeadlineSeconds` on the object-store bootstrap Job. A bootstrap whose
/// pods never schedule (e.g. a missing mover ServiceAccount, an image-pull
/// failure) otherwise never gets a `Failed` condition, so the controller never
/// finalizes and the repository hangs `Initializing` with no Event. The deadline
/// forces the Job terminal-`Failed` so `finalize_*` runs and surfaces a Warning.
/// Sized comfortably under the e2e Event-publish budget (180s).
pub const BOOTSTRAP_JOB_DEADLINE_SECS: i64 = 120;

// A repository connect/create (bootstrap) failure is surfaced as a Warning Event
// whose `reason` is the kopia error class itself (`KopiaErrorClass::as_str`, e.g.
// `AccessDenied`/`PermissionDenied`) so it matches the `Bootstrapped=False`
// condition reason and is machine-readable. Only the Event `action` (the
// remediation hint) is a controller-side constant:

/// `action` for credential-class failures (`AccessDenied`/`AuthFailure`): check
/// the repository credentials Secret and bucket/path grants.
pub const CHECK_CREDENTIALS_ACTION: &str = "CheckCredentials";

/// Machine-readable `reason` (condition + Warning Event) when a bootstrap Job
/// reaches a terminal/failed state but wrote **no** structured result — the mover
/// pod crashed, was OOM-killed/evicted, or never scheduled (e.g. a missing mover
/// ServiceAccount). A deadline kill carries its own
/// [`BOOTSTRAP_DEADLINE_EXCEEDED_REASON`] (read off the Job's `Failed`
/// condition), so this reason falls back to covering a deadline kill only on a
/// cluster whose Job conditions omit the `DeadlineExceeded` reason string.
/// Distinct from a kopia error class so the failure mode is not silently
/// conflated with a backend rejection ([`crate::io::BootstrapFailure`]).
pub const BOOTSTRAP_JOB_FAILED_REASON: &str = "BootstrapJobFailed";

/// Machine-readable `reason` (condition + Warning Event) when a bootstrap Job
/// was killed by its `activeDeadlineSeconds` before the mover could write a
/// result (issue #414). Its own reason — NOT folded into
/// [`BOOTSTRAP_JOB_FAILED_REASON`] — because the remediation is entirely
/// different: the backend may be healthy but slow (a cold-cache
/// `kopia repository connect` scales with index-blob count), so the fix is a
/// longer deadline and index compaction, not a backend/credentials hunt.
pub const BOOTSTRAP_DEADLINE_EXCEEDED_REASON: &str = "BootstrapDeadlineExceeded";

/// `BackendReachable=False` (and breaker-open `Ready`) reason when the health
/// probe / strict retry keeps being killed by the bootstrap Job deadline
/// (issue #414): "connect slower than `activeDeadlineSeconds`" — NOT
/// confirmation of an outage, so the maintenance gate
/// (`health::maintenance_may_proceed`) deliberately lets maintenance keep
/// running under this reason.
pub const PROBE_DEADLINE_EXCEEDED_REASON: &str = "ProbeDeadlineExceeded";

/// `LeaseOwned=False` (Maintenance) / `Ready=False` (RepositoryReplication)
/// reason while the gate on the target repository holds. For maintenance the
/// gate is `health::maintenance_may_proceed` (bootstrapped-before + degradation
/// cause, issue #413); for replication it is strictly `phase == Ready` (the
/// #345 breaker pauses replication).
pub const WAITING_FOR_REPOSITORY_REASON: &str = "WaitingForRepository";

/// `LeaseOwned=False` reason + Warning Event reason (Maintenance) while a Job
/// carrying the due cron slot's or the manual request's deterministic name is
/// NOT owned by this `Maintenance`'s uid — typically left behind by a deleted
/// namesake (`kubectl delete --cascade=orphan`). That slot/request waits until
/// the Job is removed (TTL-reaped or deleted by hand).
pub const FOREIGN_MAINTENANCE_JOB_REASON: &str = "ForeignJobBlocking";

/// `action` for [`FOREIGN_MAINTENANCE_JOB_REASON`]: delete the foreign Job.
pub const DELETE_FOREIGN_JOB_ACTION: &str = "DeleteForeignJob";

/// Machine-readable `reason` (condition + Warning Event) when a bootstrap connect
/// found **no** repository at the backend and `spec.create.enabled` is `false`, so
/// kopiur declined to initialize one. Distinct from a kopia error class so the
/// "just needs `create.enabled: true`" case is never conflated with a real backend
/// `NotFound` ([`crate::io::BootstrapFailure`]).
pub const REPOSITORY_NOT_INITIALIZED_REASON: &str = "RepositoryNotInitialized";
/// `action` (remediation hint) for [`REPOSITORY_NOT_INITIALIZED_REASON`]: enable
/// repository creation (or point at an existing repository).
pub const ENABLE_CREATE_ACTION: &str = "EnableRepositoryCreate";

/// Machine-readable `reason` (condition + Warning Event) when a bootstrap connect
/// found **no** repository at the backend but this repository has been `Ready`
/// before (a pinned `status.uniqueId`), so kopiur refuses to create a fresh empty
/// one over it (issue #435). The sibling of [`REPOSITORY_NOT_INITIALIZED_REASON`]
/// and deliberately distinct from it: the fix is NOT `spec.create.enabled: true`
/// (which may well already be true) — it is either restoring the backend or
/// acknowledging the wipe via
/// [`ALLOW_REINITIALIZE_ANNOTATION`].
pub const REPOSITORY_REINITIALIZE_BLOCKED_REASON: &str = "RepositoryReinitializeBlocked";
/// `action` for [`REPOSITORY_REINITIALIZE_BLOCKED_REASON`]: acknowledge the wipe
/// with the uniqueId-valued `allow-reinitialize` annotation (the condition
/// message carries the exact `kubectl annotate` command).
pub const ACKNOWLEDGE_REINITIALIZE_ACTION: &str = "AcknowledgeReinitialize";
/// Machine-readable Event `reason` when [`ALLOW_REINITIALIZE_ANNOTATION`] is
/// present but does not equal the pinned `status.uniqueId`: the ack is ignored
/// (fail-safe) and the event names the value kopiur expects.
pub const INVALID_REINITIALIZE_ACK_REASON: &str = "InvalidReinitializeAck";
/// Normal Event `reason` when a VALID [`ALLOW_REINITIALIZE_ANNOTATION`] is
/// present but the repository connected fine — the backend is not empty, so
/// there is nothing to re-initialize and kopiur wiped nothing. Emitted so the
/// user knows the ack was seen rather than silently ignored.
pub const REINITIALIZE_ACK_IGNORED_REPOSITORY_PRESENT_REASON: &str =
    "ReinitializeAckIgnoredRepositoryPresent";
/// Warning Event `reason` when a VALID [`ALLOW_REINITIALIZE_ANNOTATION`] is
/// present on a repository that is NOT `Ready`, but whose parked verdict is not
/// the wiped-repository one (`RepositoryReinitializeBlocked` / the breaker's
/// `RepositoryVanished`) — an unreachable backend, a wrong password, a deadline,
/// an unbound mount. The ack is DORMANT there by design (review wave 2, finding
/// 1a: an ack left in a GitOps manifest must never re-initialize over a later,
/// unrelated excursion), and this event names the verdict that keeps it so.
pub const REINITIALIZE_ACK_DORMANT_REASON: &str = "ReinitializeAckDormant";

/// The bootstrap Job annotation recording the `allow-reinitialize` ack value the
/// launch was made with — the ack-side twin of
/// [`BOOTSTRAP_GENERATION_ANNOTATION`]. An annotation edit does not bump
/// `metadata.generation`, so without this stamp a terminal bootstrap Job would
/// keep being re-read (and its stale "reinitialize blocked" verdict re-published)
/// until the kube TTL reaped it, ignoring a freshly-applied ack for minutes.
pub const BOOTSTRAP_REINIT_ACK_ANNOTATION: &str = "kopiur.home-operations.com/bootstrap-reinit-ack";

/// `action` for the source-side `spec.seed` failures (issue #380): the seed
/// source is not usable — a mis-pointed bucket/prefix, or a mirror that was
/// never written. The seeding bootstrap keeps retrying, so the fix is to point
/// `spec.seed.from` somewhere real (or set `allowEmptySource`).
pub const CHECK_SEED_SOURCE_ACTION: &str = "CheckSeedSource";
/// `action` for the seed failures kopiur RESUMES by itself (an interrupted copy:
/// `SeedIncomplete`/`SeedLeftEmpty`, issue #380). Nothing at the backend should
/// be deleted — the next bootstrap continues the copy — so the only human action
/// is to give the copy room to finish (raise
/// `spec.seed.failurePolicy.activeDeadlineSeconds`) if it keeps being cut short.
pub const AWAIT_SEED_RESUME_ACTION: &str = "AwaitSeedResume";

// The mover-skew guard's `reason` lives in `kopiur_api::consts` beside the other
// `Seeded` reasons, not here: `kopiur_api::gates` registers it, and the
// phase-ratchet rule keeps a gating condition's strings in the api crate.
/// `action` for [`kopiur_api::consts::SEED_MOVER_TOO_OLD_REASON`]: upgrade the
/// mover image.
pub const UPGRADE_MOVER_IMAGE_ACTION: &str = "UpgradeMoverImage";

/// `action` for [`kopiur_mover::bootstrap::BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS`]:
/// the mover disagreed with itself. Not a repository problem and not retryable —
/// the same inputs reproduce the same contradiction — so the remediation is to
/// report it.
pub const REPORT_KOPIUR_BUG_ACTION: &str = "ReportKopiurBug";

/// `reason` for the `RepositorySeeded` Normal Event published when a
/// `spec.seed` actually copied this repository's initial contents in (#380).
pub const REPOSITORY_SEEDED_REASON: &str = "RepositorySeeded";
/// `action` for [`REPOSITORY_SEEDED_REASON`]: seeded history is adopted by
/// re-applying `SnapshotPolicy`s, and GFS retention prunes beyond-budget points
/// immediately — so review retention/`defaultDeletionPolicy` before doing that.
pub const REVIEW_SEEDED_HISTORY_ACTION: &str = "ReviewSeededHistory";

/// Condition type for the opt-in backend health probe (`spec.health.probe`).
/// `True` = the last probe reached the backend and the kopia repository is
/// present; `False` with reason [`REPOSITORY_VANISHED_REASON`] or
/// [`BACKEND_UNREACHABLE_REASON`] = the debounced probe found a problem.
/// NON-BLOCKING: the repository stays `Ready` and backups/replication keep
/// running — this is an *alert*, never an outage gate (mirrors
/// [`INDEX_BLOB_HEALTH_CONDITION`]). Wire-visible.
pub const BACKEND_REACHABLE_CONDITION: &str = "BackendReachable";
/// `reason` on [`BACKEND_REACHABLE_CONDITION`] when the probe succeeded.
pub const BACKEND_REACHABLE_REASON: &str = "Reachable";
/// `reason` (condition + Warning event) when the probe found the backend
/// **reachable but the kopia repository absent** (format blob gone) for a
/// repository that was previously `Ready` — a candidate *vanished* repository.
/// Distinct from [`REPOSITORY_NOT_INITIALIZED_REASON`] precisely so the
/// dangerous "set spec.create.enabled: true" advice is NEVER shown for a wipe.
pub const REPOSITORY_VANISHED_REASON: &str = "RepositoryVanished";
/// `reason` when the probe could not confirm an empty repository — the backend is
/// unreachable, the mount/path is missing, or credentials/lock failed. NOT a
/// wipe; kopiur never acts on it.
pub const BACKEND_UNREACHABLE_REASON: &str = "BackendUnreachable";
/// `action` for [`REPOSITORY_VANISHED_REASON`]: a human must verify the backend is
/// truly empty (data blobs may still remain) before any deliberate re-create.
/// kopiur deliberately does NOT auto-recreate.
pub const VERIFY_BACKEND_ACTION: &str = "VerifyBackendBeforeRecreate";
