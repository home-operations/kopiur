//! Well-known wire-contract strings: the finalizer, labels, annotations, and
//! condition types that form kopiur's public Kubernetes surface (ADR §4.5,
//! ADR-0005 §2/§14(c)).
//!
//! These live in `kopiur-api` — not the controller — because they are part of
//! the API contract itself: external tooling (the `kubectl kopiur` plugin,
//! GitOps health checks, user automation) must agree on them byte-for-byte
//! with the operator. Controller-internal reasons/actions/deadlines stay in
//! `kopiur-controller`'s own `consts` module.

/// The finalizer every `Snapshot` carries so the operator can run snapshot
/// cleanup before the CR is removed (ADR §4.5 / SKILL "Snapshot lifecycle =
/// CR lifecycle").
pub const SNAPSHOT_CLEANUP_FINALIZER: &str = "kopiur.home-operations.com/snapshot-cleanup";

/// The finalizer a populator `Restore` carries once it runs centrally
/// (`ClusterRepository.spec.execution.mode: Central`). Its prime PVCs and mover
/// Jobs then live in the operator namespace, where no owner reference can reach
/// them, so the operator deletes them before the `Restore` is removed.
pub const RESTORE_CENTRAL_CLEANUP_FINALIZER: &str =
    "kopiur.home-operations.com/central-restore-cleanup";

/// Label on every object a central populator `Restore` creates in the operator
/// namespace (its prime PVCs and mover Jobs), carrying the `Restore`'s UID. It
/// stands in for the owner reference those objects cannot have, and it is how
/// `kubectl kopiur logs restore` finds the mover Job there.
pub const CENTRAL_RESTORE_UID_LABEL: &str = "kopiur.home-operations.com/restore-uid";

/// Repo-offline escape hatch: when present, the finalizer is removed *without*
/// contacting the repository, the snapshot is recorded orphaned, and a
/// `SnapshotOrphaned` event is emitted (ADR §4.5).
pub const SKIP_SNAPSHOT_CLEANUP_ANNOTATION: &str =
    "kopiur.home-operations.com/skip-snapshot-cleanup";

/// Label mirroring a `Snapshot`'s origin (`scheduled`/`manual`/`discovered`).
pub const ORIGIN_LABEL: &str = "kopiur.home-operations.com/origin";
/// Label keying a discovered `Snapshot` to its kopia snapshot id (dedup, §2.1).
pub const SNAPSHOT_ID_LABEL: &str = "kopiur.home-operations.com/snapshot-id";
/// Label keying a discovered `Snapshot` to the owning Repository UID (dedup).
pub const REPOSITORY_UID_LABEL: &str = "kopiur.home-operations.com/repository-uid";
/// Label naming the `SnapshotPolicy` a `Snapshot` was produced from.
pub const CONFIG_LABEL: &str = "kopiur.home-operations.com/config";

/// Label naming the `SnapshotSchedule` that fired a scheduled `Snapshot`
/// (selector for a schedule's own children, distinct from [`CONFIG_LABEL`]
/// under `policySelector` fan-out).
pub const SCHEDULE_LABEL: &str = "kopiur.home-operations.com/schedule";

/// Label naming the `SnapshotReplication` CR that minted an
/// `origin: replicated` dest-side copy `Snapshot` — the selector a replication
/// run (and its pruning pass) uses to find its own copies. Stamped at CREATE,
/// alongside [`ORIGIN_LABEL`]/[`SNAPSHOT_ID_LABEL`]/[`REPOSITORY_UID_LABEL`].
/// Lives in `kopiur-api` because the CLI and user automation must agree on it
/// byte-for-byte. (Nothing stamps it yet — reserved by the shared-foundations
/// milestone of #368.)
pub const SNAPSHOT_REPLICATION_LABEL: &str = "kopiur.home-operations.com/snapshot-replication";

/// Label tying a blob-replication mover Job back to its owning
/// `RepositoryReplication` — the single-flight selector the controller uses,
/// and the selector `kubectl kopiur replication run` prints when a requested
/// run fails and the user needs the Job's logs. Lives here, next to
/// [`SNAPSHOT_REPLICATION_LABEL`], because the controller and the CLI must
/// agree on it byte-for-byte; a copy in either would drift silently.
pub const REPLICATION_LABEL: &str = "kopiur.home-operations.com/replication";

/// Label naming the shared CSI `VolumeGroupSnapshot` a fanned-out `Snapshot`
/// stages from — carried by BOTH the member `Snapshot` CRs and the
/// `VolumeGroupSnapshot` object itself.
///
/// This is the group's only join key, which makes it load-bearing rather than
/// decorative. The `VolumeGroupSnapshot` deliberately has **no**
/// ownerReferences (see `io::group_staging`): every candidate owner is either
/// absent for a manual run, long-lived enough that GC never fires, or — for a
/// "leader" member — liable to be pruned while siblings are still restoring
/// from the group's member snapshots. So one label selector answers both "who
/// are my siblings" and "does any live member still need this group", and the
/// reaper fails CLOSED when that read fails.
///
/// Lives in `kopiur-api`, not `kopiur-controller`, because the CLI (to filter a
/// fan-out) and the webhook (to stamp it on a hand-applied member) both need it
/// and neither can depend on the controller crate.
pub const GROUP_LABEL: &str = "kopiur.home-operations.com/group";

/// Label naming the operation a mover `Job` performs, for Jobs whose owning CR
/// doesn't record the Job name in status (e.g. `Restore`). Values:
/// [`OP_RESTORE`], [`OP_RESTORE_TARGET`].
pub const OP_LABEL: &str = "kopiur.home-operations.com/op";
/// [`OP_LABEL`] value for a `Restore`'s mover Job.
pub const OP_RESTORE: &str = "restore";
/// [`OP_LABEL`] value for a `Restore`'s operator-created target PVC.
pub const OP_RESTORE_TARGET: &str = "restore-target";

/// Label marking a mover `Job` as an interactive data-plane *session* pod
/// (spawned by `kubectl kopiur browse`/`ls`/`cat`/`download`, not by the
/// operator). Value: [`SESSION_BROWSE`]. Wire-visible: the CLI finds (and
/// reuses) a warm session by this selector, and `session end` deletes by it.
pub const SESSION_LABEL: &str = "kopiur.home-operations.com/session";
/// [`SESSION_LABEL`] value for a read-only browse session.
pub const SESSION_BROWSE: &str = "browse";
/// Label keying a session `Job` to the repository it holds open, as
/// `<kind>-<name>` (e.g. `Repository-nas`). One warm session per repository:
/// the CLI selects on this so two snapshots in the same repository share a pod.
pub const SESSION_REPO_LABEL: &str = "kopiur.home-operations.com/session-repo";
/// Label on a browse session `Job` that loads copies of credential Secrets
/// living in another namespace, which the operator writes for it. The
/// operator watches only Jobs carrying it, with [`SESSION_CREDS_PROJECTED`].
pub const SESSION_CREDS_LABEL: &str = "kopiur.home-operations.com/session-creds";
/// [`SESSION_CREDS_LABEL`] value: the session's credentials are projected.
pub const SESSION_CREDS_PROJECTED: &str = "projected";
/// Annotation naming the `Snapshot` (in the Job's own namespace) a browse
/// session was started for. The operator re-checks that snapshot's pinned
/// `credentialProjection` before copying anything, so a Job alone, without a
/// snapshot that opted in, never gets credentials.
pub const SESSION_SNAPSHOT_ANNOTATION: &str = "kopiur.home-operations.com/session-snapshot";
/// Annotation the operator writes on a projected browse session `Job` when it
/// will not copy the credentials, holding why and what to change; removed once
/// the copy is written. The person browsing can read a Job but not its Events,
/// so this is how the session's wait learns of a refusal and says so at once.
pub const SESSION_CREDS_REFUSED_ANNOTATION: &str =
    "kopiur.home-operations.com/session-creds-refused";
/// How often the operator re-checks a browse session it refused, in seconds.
/// Shared so a session reused after someone fixed a gate knows how long a
/// refusal still on the Job may be stale.
pub const SESSION_CREDS_RECHECK_SECS: u64 = 15;

/// Annotation requesting an out-of-band `Maintenance` run NOW (Flux-style
/// reconcile trigger). Value: an RFC3339 timestamp; a NEW timestamp requests a
/// new run (re-applying the same value is a no-op once handled). Usable from
/// bare `kubectl annotate` or `kubectl kopiur maintenance run`.
pub const RUN_REQUESTED_ANNOTATION: &str = "kopiur.home-operations.com/run-requested";
/// Companion annotation selecting the run kind: `quick` (default) or `full`
/// (see `kopiur_api::maintenance::ManualRunMode`).
pub const RUN_MODE_ANNOTATION: &str = "kopiur.home-operations.com/run-mode";

/// Acknowledges an intentional identity-affecting change on UPDATE. Two surfaces
/// share it:
/// - a `SnapshotPolicy`'s own resolved kopia identity (`username@hostname`, or a
///   source's path) — see `ValidationError::IdentityWouldFork`;
/// - a `Repository`/`ClusterRepository`'s `identityDefaults` (`cluster`,
///   `hostnameExpr`, `usernameExpr`), which every consumer policy relying on
///   those defaults re-resolves against on its next reconcile/backup — see
///   `ValidationError::RepositoryIdentityWouldFork`.
///
/// Without it, the webhook **rejects** the edit when it would re-identify
/// (a) policy/(consumer policies) with existing snapshot history, because new
/// snapshots land under a new kopia source: restore/verify/`fromPolicy` resolve
/// the new identity (old history is reachable only via
/// `Restore.spec.source.identity`), while old- and new-lineage `Snapshot` CRs
/// keep competing in the policy's one GFS retention timeline. Any
/// **non-empty** value acknowledges the re-identification for that admission
/// (presence-only, mirroring [`SKIP_SNAPSHOT_CLEANUP_ANNOTATION`]; a specific
/// value isn't required because an edit can change more than one identity
/// component at once, and the operator-resolved string is not something the
/// author can pre-compute). Lives here because the operator and any GitOps/user
/// automation must agree on it byte-for-byte.
pub const ALLOW_IDENTITY_CHANGE_ANNOTATION: &str =
    "kopiur.home-operations.com/allow-identity-change";

/// Marks a `Snapshot` the OPERATOR is deleting as part of its own lifecycle,
/// stamped immediately before the delete call. Values: `PrunedBy` annotation
/// values (`retention`, `failed-history`, `policy-cascade`,
/// `replication-retention`). The Snapshot finalizer uses it to
/// distinguish Kopiur's own prunes from external deletions (GC cascades,
/// kubectl, third-party controllers); external destructive deletions are
/// subject to the schedule-cascade guard and the mass-deletion breaker,
/// operator prunes are not. Any unrecognized value is treated as EXTERNAL
/// (fail-safe). Wire-visible: users and tooling may read it on terminating CRs.
pub const PRUNED_BY_ANNOTATION: &str = "kopiur.home-operations.com/pruned-by";

/// Acknowledges a mass-deletion wave on a `Repository`/`ClusterRepository`.
/// Value: an RFC3339 timestamp. A HELD external deletion is released iff its
/// Snapshot's `metadata.deletionTimestamp` <= this value — "I approve what is
/// pending NOW". Deliberately VALUED (unlike the presence-only
/// allow-identity-change ack, consumed at a single admission instant): this
/// annotation is read continuously by the controller, so a presence-only ack
/// left behind (or committed to Git) would disarm the breaker forever. With
/// the timestamp, a stale ack is inert against any LATER wave, nothing ever
/// needs to remove it, and the operator never edits user metadata. The
/// controller clamps the effective value to <= its own now (clock-skew guard);
/// an unparseable value is ignored (Warning event on the repository).
pub const ALLOW_MASS_DELETION_ANNOTATION: &str = "kopiur.home-operations.com/allow-mass-deletion";

/// Acknowledges a deliberate RE-INITIALIZATION of a `Repository`/`ClusterRepository`
/// whose backend was wiped: kopiur refuses to auto-create a fresh kopia repository
/// over a once-`Ready` one (the pinned `status.uniqueId`), and this annotation is
/// the human "yes, I know the history is gone — make a new one".
///
/// Value: the repository's CURRENT `status.uniqueId`, verbatim. Honored only while
/// it equals that pin, which is what makes it **self-expiring**: the moment the
/// re-initialize succeeds a NEW unique id is minted, the annotation no longer
/// matches, and the ack is inert — so a copy left behind in a GitOps manifest can
/// never authorize a second wipe. Contrast with
/// [`ALLOW_MASS_DELETION_ANNOTATION`] (an RFC3339 timestamp, compared against each
/// pending deletion) and with [`ALLOW_IDENTITY_CHANGE_ANNOTATION`] (presence-only,
/// consumed at a single admission instant): this one is read continuously by the
/// controller, so it needs a value that goes stale on its own. kopiur never writes
/// or removes it — there is no "honored" stamp to keep in sync.
///
/// A value that is present but does NOT match the pin is ignored (fail-safe) and
/// raises one Warning event naming the expected value.
pub const ALLOW_REINITIALIZE_ANNOTATION: &str = "kopiur.home-operations.com/allow-reinitialize";

/// Annotation stamped on a `Repository`/`ClusterRepository` (writer: the policy
/// reconciler, M6) to REQUEST an on-demand catalog scan — e.g. after adopting a
/// delete-then-recreated repository, so its discovered snapshots materialize
/// immediately instead of waiting for the next spec change or (opt-in) periodic
/// refresh. The RFC3339 timestamp VALUE is an opaque token: honored once via
/// `status.catalog.scanRequestHonored` (equality, never a `lastRefreshAt`
/// comparison), and rate-limited via `status.catalog.scanRequestAttemptAt` so a
/// pending token against an unreachable backend cannot recreate bootstrap Jobs on
/// every reconcile.
pub const CATALOG_SCAN_REQUESTED_ANNOTATION: &str =
    "kopiur.home-operations.com/catalog-scan-requested-at";

/// Annotation a user stamps on a `SnapshotPolicy` to REQUEST that its persistent
/// mover-cache PVCs are deleted, so the next run creates them again (at a
/// smaller `capacity`, on another StorageClass, or to drop a damaged cache).
/// It exists because a policy whose movers run in the operator namespace
/// (`execution.mode: Central`) keeps its cache PVC there, where its author
/// cannot delete it. The VALUE is an opaque token (a timestamp by convention):
/// honored once via `status.cache.resetRequestHonored` (equality). The cache is
/// rebuilt; no backup data is lost.
pub const CACHE_RESET_REQUESTED_ANNOTATION: &str =
    "kopiur.home-operations.com/cache-reset-requested-at";

/// The API version string for kopiur CRDs (used in mover `TargetRef`s and
/// `kubectl -o name`-style output).
pub const API_VERSION: &str = "kopiur.home-operations.com/v1alpha1";

/// Pod label opting a mover pod into the **azure-workload-identity** mutating
/// webhook: pods carrying `azure.workload.identity/use: "true"` and running as
/// a federated `ServiceAccount` get `AZURE_TENANT_ID`/`AZURE_CLIENT_ID`/
/// `AZURE_FEDERATED_TOKEN_FILE` (and the projected token volume) injected —
/// exactly the env kopia's azure backend binds its credential flags to. Stamped
/// by the operator (and the CLI's browse sessions) on every mover pod for a
/// repository whose azure backend uses `auth.workloadIdentity`. Lives here
/// because the operator and `kubectl kopiur` must agree on it byte-for-byte.
pub const AZURE_WORKLOAD_IDENTITY_LABEL: &str = "azure.workload.identity/use";
/// The [`AZURE_WORKLOAD_IDENTITY_LABEL`] value opting the pod in.
pub const AZURE_WORKLOAD_IDENTITY_LABEL_VALUE: &str = "true";

/// The standard `app.kubernetes.io/managed-by` label key. Stamped on **every**
/// operator-created object (mover Jobs, work-spec ConfigMaps, cache PVC, minted
/// mover SA/RoleBinding, projected credential Secret, CSI VolumeSnapshots) so
/// Argo/Flux recognize them as controller-owned and neither prune nor report them
/// `OutOfSync` (ADR-0005 §14(c)).
pub const MANAGED_BY_LABEL: &str = "app.kubernetes.io/managed-by";
/// The [`MANAGED_BY_LABEL`] value identifying kopiur-managed objects.
pub const MANAGED_BY_VALUE: &str = "kopiur";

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

/// `Repository`/`ClusterRepository` condition recording whether a `Maintenance`
/// covers it (ADR §3.7). Wire-visible: GitOps health checks and the kubectl
/// plugin's `status` read it.
pub const MAINTENANCE_CONFIGURED_CONDITION: &str = "MaintenanceConfigured";

/// `Repository`/`ClusterRepository` condition reporting content-index-blob
/// health (ADR-0005 §13). `True` = healthy (count under threshold); `False`
/// with reason `TooManyIndexBlobs` = the index is growing unbounded because
/// maintenance isn't compacting. NON-BLOCKING: the repository stays `Ready` and
/// GitOps health gates are not tripped — it's a degradation warning, not an
/// outage. Wire-visible (the kubectl plugin's `status` reads it).
pub const INDEX_BLOB_HEALTH_CONDITION: &str = "IndexBlobHealth";

/// Default `spec.health.indexBlobWarnThreshold`: the index-blob count above which
/// the reconciler warns that maintenance isn't keeping up. A freshly-compacted
/// repo sits near zero; a wedged-maintenance repo climbs unbounded (a real one
/// reached 1448). Conservative so it only fires when maintenance is clearly
/// behind. Overridable per-repo; `0` disables the warning. Part of the documented
/// API contract, so it lives here rather than in the controller.
pub const DEFAULT_INDEX_BLOB_WARN_THRESHOLD: i64 = 1000;

/// Default catalog re-scan cadence when `spec.catalog.refreshInterval` is unset:
/// how often a `Ready` repository re-lists its kopia snapshots to materialize
/// (and expire) `origin: discovered` `Snapshot` CRs. Part of the documented API
/// contract (field-reference), so it lives here rather than in the controller.
pub const DEFAULT_CATALOG_REFRESH_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(3600);

/// Floor for `spec.catalog.refreshInterval`, enforced at admission. Each re-scan
/// of an object-store repository runs a short mover Job; anything faster than
/// this is Job churn with no operational value.
pub const MIN_CATALOG_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Default `spec.health.probe.enabled` when unset: the periodic backend health
/// probe is ON by default (#345). The probe is the sensor for the repository
/// circuit breaker — with the default `onFailure: Degrade`, a sustained backend
/// failure moves the repository to `Degraded` and pauses backups until a
/// re-connect succeeds — so it must run unless the user explicitly opts out with
/// `enabled: false`. Part of the documented API contract, so it lives here, not
/// in the controller.
pub const DEFAULT_HEALTH_PROBE_ENABLED: bool = true;

/// Default `spec.health.probe.interval` when unset: how often the backend
/// health probe re-connects a `Ready` repository to confirm the kopia repository
/// still exists at the backend. Conservative — a vanished/unreachable
/// repository is rare and the probe runs a short mover Job — so it leans long.
/// Part of the documented API contract, so it lives here, not in the controller.
pub const DEFAULT_HEALTH_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1800);

/// Floor for `spec.health.probe.interval`, enforced at admission. Each probe runs
/// a short mover Job (object-store / volume-backed) or an in-process connect;
/// anything faster than this is Job churn with no operational value. Shares the
/// 30s floor with the catalog re-scan for the same reason.
pub const MIN_HEALTH_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Default `spec.health.probe.failureThreshold`: how many *consecutive* failing
/// probes must accumulate before the loud `RepositoryVanished` / `BackendReachable=False`
/// condition is raised, an event fired, and — under the default
/// `onFailure: Degrade` — the repository moved to `Degraded` (pausing backups).
/// Debounces a single transient blip (an S3 list-after-delete race, a NAS
/// reboot, a credential-rotation moment) from alarming on-call, tripping the
/// breaker, or nudging a destructive manual recreate.
pub const DEFAULT_HEALTH_PROBE_FAILURE_THRESHOLD: i64 = 3;

/// Default `SnapshotSchedule.spec.failedJobsHistoryLimit` when unset: how many
/// `Failed` `Snapshot` CRs from a schedule to retain (the rest are pruned). Bounds
/// failure history so a schedule firing against a persistently-failing precondition
/// or backend doesn't accumulate `Failed` CRs forever. GFS retention applies only to
/// successful snapshots, so this is the *only* bound on failures (ADR-0003). Part of
/// the documented API contract, so it lives here, not in the controller.
pub const DEFAULT_FAILED_JOBS_HISTORY_LIMIT: u32 = 10;

/// The effective failed-history limit: `failedJobsHistoryLimit` when set, else
/// [`DEFAULT_FAILED_JOBS_HISTORY_LIMIT`]. `Some(0)` keeps no failed snapshots.
pub fn effective_failed_jobs_history_limit(limit: Option<u32>) -> u32 {
    limit.unwrap_or(DEFAULT_FAILED_JOBS_HISTORY_LIMIT)
}

/// Default bound on a stream producer/consumer command (a `stream` source's
/// `workloadExec.timeout`, or a `streamExec` restore target's) when `timeout` is
/// unset. Generous enough for a large logical dump, finite so a wedged command
/// cannot pin a mover Job forever. Both resolution sites (backup Job build and
/// restore Job build) map absent-or-unparseable → exactly this value, which is
/// what makes emitting it as a schema `default:` behavior-preserving. Part of the
/// documented API contract (field-reference), so it lives here rather than in the
/// controller.
pub const DEFAULT_STREAM_TIMEOUT_SECS: u64 = 3600;

/// Default `spec.deletionProtection.threshold` (0 disables). 10 pending
/// external destructive deletions is far above legitimate manual cleanup but
/// far below a tooling-driven cascade (the motivating incident was ~600).
pub const DEFAULT_MASS_DELETION_THRESHOLD: u32 = 10;

/// The effective mass-deletion breaker threshold: `deletionProtection.threshold`
/// when set, else [`DEFAULT_MASS_DELETION_THRESHOLD`]. `Some(0)` disables the breaker.
pub fn effective_mass_deletion_threshold(p: Option<&crate::common::DeletionProtectionSpec>) -> u32 {
    p.and_then(|d| d.threshold)
        .unwrap_or(DEFAULT_MASS_DELETION_THRESHOLD)
}

/// The effective per-repository mover-Job concurrency cap:
/// `concurrency.maxConcurrentJobs` when set to a NON-ZERO value, else `None`
/// (uncapped). An absent `concurrency` block, an absent `maxConcurrentJobs`, and
/// an explicit `0` all mean the same thing — no limit — so all three collapse to
/// `None`.
///
/// Deliberately returns an `Option<NonZeroUsize>` rather than the plain scalar
/// [`effective_mass_deletion_threshold`] returns for its neighbouring breaker.
/// That resolver can use `0` as its own disable sentinel because the value it
/// yields is a *count to compare against*; here the value is a *capacity*, and
/// `Some(0)` would read as "admit nothing" — a repository that never runs a Job
/// again. Encoding "uncapped" in the `Option` and non-zero-ness in the type makes
/// that state unrepresentable rather than merely untested, and the caller's
/// `match`/`if let` is then forced to spell out the uncapped path.
///
/// ```
/// use kopiur_api::common::ConcurrencySpec;
/// use kopiur_api::consts::effective_max_concurrent_jobs;
///
/// // No block at all, no field, and an explicit 0 are the same state: uncapped.
/// assert_eq!(effective_max_concurrent_jobs(None), None);
/// assert_eq!(
///     effective_max_concurrent_jobs(Some(&ConcurrencySpec { max_concurrent_jobs: None, max_concurrent_delete_jobs: None })),
///     None,
/// );
/// assert_eq!(
///     effective_max_concurrent_jobs(Some(&ConcurrencySpec { max_concurrent_jobs: Some(0), max_concurrent_delete_jobs: None })),
///     None,
/// );
/// // A positive value caps the pool.
/// assert_eq!(
///     effective_max_concurrent_jobs(Some(&ConcurrencySpec { max_concurrent_jobs: Some(3), max_concurrent_delete_jobs: None }))
///         .map(|n| n.get()),
///     Some(3),
/// );
/// ```
pub fn effective_max_concurrent_jobs(
    spec: Option<&crate::common::ConcurrencySpec>,
) -> Option<std::num::NonZeroUsize> {
    spec.and_then(|c| c.max_concurrent_jobs)
        .and_then(|n| std::num::NonZeroUsize::new(n as usize))
}

/// The longest `Job` name that stays valid once Kubernetes derives child object
/// names from it (#547): **57**, not 63.
///
/// Kubernetes 1.37's `WorkloadWithJob` creates a pod-group template named
/// `<job>-pgt-0` for each Job, and that name must itself fit the 63-character
/// DNS-label limit, so a Job name may use at most `63 - len("-pgt-0")` = 57.
/// (Pod names are not the constraint: they come from `generateName`, which the
/// apiserver truncates.) Generated Job names are capped to this; a Job whose name
/// IS a user-chosen CR name (a `Snapshot`'s backup Job, a `Restore`'s Job) cannot
/// be renamed, so admission warns when such a name is longer.
pub const JOB_NAME_MAX: usize = 57;

/// The per-repository snapshot-delete batch default when
/// `concurrency.maxConcurrentDeleteJobs` is absent: one batch at a time
/// (single-flight). See [`effective_max_concurrent_delete_jobs`].
pub const DEFAULT_MAX_CONCURRENT_DELETE_JOBS: std::num::NonZeroUsize = std::num::NonZeroUsize::MIN;

/// The effective per-repository cap on live snapshot-delete batch Jobs:
/// `concurrency.maxConcurrentDeleteJobs` when set, else
/// [`DEFAULT_MAX_CONCURRENT_DELETE_JOBS`] (1). Unlike
/// [`effective_max_concurrent_jobs`] there is NO uncapped state: parallel bulk
/// deletes against one repository only multiply index loads (issue #477). An
/// explicit `0` is refused at admission; should one reach the controller anyway
/// it also resolves to the default rather than to "delete nothing, forever".
///
/// ```
/// use kopiur_api::common::ConcurrencySpec;
/// use kopiur_api::consts::effective_max_concurrent_delete_jobs;
///
/// assert_eq!(effective_max_concurrent_delete_jobs(None).get(), 1);
/// let two = ConcurrencySpec { max_concurrent_delete_jobs: Some(2), ..Default::default() };
/// assert_eq!(effective_max_concurrent_delete_jobs(Some(&two)).get(), 2);
/// ```
pub fn effective_max_concurrent_delete_jobs(
    spec: Option<&crate::common::ConcurrencySpec>,
) -> std::num::NonZeroUsize {
    spec.and_then(|c| c.max_concurrent_delete_jobs)
        .and_then(|n| std::num::NonZeroUsize::new(n as usize))
        .unwrap_or(DEFAULT_MAX_CONCURRENT_DELETE_JOBS)
}

/// Pool-membership label stamped on every mover `Job` that counts toward its
/// repository's `spec.concurrency.maxConcurrentJobs`: backup, restore, and the
/// SOURCE side of a `RepositoryReplication`/`SnapshotReplication`. One selector
/// therefore counts a repository's whole in-flight pool.
///
/// The value is `kopiur_controller::naming::repo_label` over the repository's
/// **normalized** ref — `<=40-char name prefix>-<hash8>`, the same value the
/// batch-delete single-flight label `kopiur.home-operations.com/delete-repo`
/// carries. Deliberately NOT the
/// `<kind>-<name>` shape of [`SESSION_REPO_LABEL`]: that spelling cannot
/// distinguish two `Repository`s of the same name in different namespaces, and
/// merging their pools would silently halve each one's cap. The hash is over
/// `repository:{ns}/{name}` / `clusterrepository:{name}`, so namespace and kind
/// both discriminate.
///
/// Maintenance, verification, pin, snapshot-delete batch, bootstrap/discovery and
/// browse-session Jobs deliberately do NOT carry it — they are operator-driven
/// housekeeping (or an interactive session), excluded from the pool so a
/// saturated backup queue can never starve them.
pub const REPO_POOL_LABEL: &str = "kopiur.home-operations.com/repo-pool";

/// `Repository`/`ClusterRepository` condition: pending external destructive
/// deletions for this repository are at/above the breaker threshold and held.
pub const MASS_DELETION_HELD_CONDITION: &str = "MassDeletionHeld";

/// `reason` for [`MASS_DELETION_HELD_CONDITION`] = `True` on a
/// `Repository`/`ClusterRepository`: pending external destructive deletions for
/// this repository are at/above its breaker threshold.
pub const MASS_DELETION_THRESHOLD_EXCEEDED_REASON: &str = "ThresholdExceeded";

// --- Structural-gate conditions/reasons (shared with `kubectl kopiur doctor`) -
//
// These are the condition `type`/`reason` pairs the reconcilers stamp when work
// is BLOCKED on something only a human can change (a namespace opt-in, a Secret,
// an acknowledgement annotation). They live here — not in `kopiur-controller` —
// because the CLI's `doctor` must recognize them byte-for-byte; the typed
// registry in [`crate::gates`] is the shared enumeration built from them, and
// the controller re-exports each name so its call sites are unchanged.

/// Namespace annotation a cluster admin sets to allow elevated (root/privileged)
/// movers in that namespace (ADR §4.11/§G16). Without it, a `SnapshotPolicy` whose
/// `spec.mover` requests privilege is refused — a tenant could otherwise reuse the
/// minted mover ServiceAccount at that privilege. Mirrors VolSync's
/// `volsync.backube/privileged-movers`.
pub const PRIVILEGED_MOVERS_ANNOTATION: &str = "kopiur.home-operations.com/privileged-movers";
/// Namespace annotation a cluster admin sets to allow `stream` backup sources in
/// that namespace.
///
/// Separate from [`PRIVILEGED_MOVERS_ANNOTATION`] because it gates a different
/// capability: not an elevated container, but `pods/exec` — the ability to run
/// commands inside OTHER pods in the namespace. Kubernetes separates that verb from
/// ordinary write access deliberately, and without this gate anyone who can create a
/// `SnapshotPolicy` in a namespace would effectively acquire it.
pub const STREAM_EXEC_ANNOTATION: &str = "kopiur.home-operations.com/stream-exec-movers";
/// `Snapshot`/`Restore` condition surfaced when a privileged mover is requested in a
/// namespace that has not opted in — `False` carries the actionable message.
pub const MOVER_PERMITTED_CONDITION: &str = "MoverPermitted";
/// `reason`/Event reason for [`MOVER_PERMITTED_CONDITION`] = `False`.
pub const PRIVILEGED_MOVER_NOT_PERMITTED_REASON: &str = "PrivilegedMoverNotPermitted";

/// `reason`/Event reason for [`MOVER_PERMITTED_CONDITION`] = `False` when a
/// `stream` source is used in a namespace that has not opted in to
/// [`STREAM_EXEC_ANNOTATION`].
pub const STREAM_EXEC_NOT_PERMITTED_REASON: &str = "StreamExecNotPermitted";

/// `SnapshotSchedule` condition recording whether the schedule is able to fire
/// its next slot. Set `False` (with [`BLOCKED_ON_UNREADABLE_RUN_REASON`]) when
/// the concurrency gate is held by a `Snapshot` whose `status.phase` this build
/// cannot interpret.
pub const SCHEDULE_RUNNABLE_CONDITION: &str = "ScheduleRunnable";
/// `reason`/Event reason for [`SCHEDULE_RUNNABLE_CONDITION`] = `False`: a
/// previous run of this schedule sits at a phase string written by a NEWER
/// kopiur, so this build can never observe it reach a terminal phase. Under the
/// default `concurrencyPolicy: Forbid` that stops the schedule permanently, and
/// nothing about the `SnapshotSchedule` itself would otherwise say so — the
/// silent-wedge shape of #359, one kind removed.
pub const BLOCKED_ON_UNREADABLE_RUN_REASON: &str = "BlockedOnUnreadableRun";

/// `Snapshot` condition recording whether its repository accepts writes (§11). Set
/// `False` (with [`REPOSITORY_READ_ONLY_REASON`]) when a backup is refused because
/// the repository is `mode: ReadOnly`.
pub const REPOSITORY_WRITABLE_CONDITION: &str = "RepositoryWritable";
/// `reason`/Event reason when a backup or maintenance is refused on a `ReadOnly`
/// repository (ADR-0005 §11).
pub const REPOSITORY_READ_ONLY_REASON: &str = "RepositoryReadOnly";

/// `Snapshot`/`Restore` condition surfaced when the mover Job's credential Secret is
/// absent from the workload namespace — `False` carries the actionable message
/// (which Secret, which namespace, why, and how to fix). ADR §4.12.
pub const CREDENTIALS_AVAILABLE_CONDITION: &str = "CredentialsAvailable";
/// `reason`/Event reason for [`CREDENTIALS_AVAILABLE_CONDITION`] = `False`.
pub const MISSING_CREDENTIALS_REASON: &str = "MissingCredentialsSecret";
/// `reason`/Event reason for [`CREDENTIALS_AVAILABLE_CONDITION`] = `False` when
/// the missing dependency is the **workload-identity ServiceAccount** the
/// backend's `auth.workloadIdentity` names (the user creates it; kopiur never
/// does — its cloud annotations are the user's federation contract).
pub const MISSING_SERVICE_ACCOUNT_REASON: &str = "MissingServiceAccount";
/// `reason`/Event reason for [`CREDENTIALS_AVAILABLE_CONDITION`] = `False` when
/// the missing dependency is the backend's `tls.caBundleRef` **ConfigMap** (or
/// its key): the PEM CA bundle the mover needs to verify a private-CA S3
/// endpoint. The user creates it; a ConfigMap that never appears never
/// self-heals, so this is a structural gate
/// ([`crate::gates::MISSING_CA_BUNDLE_GATE`]), not just a transient retry.
pub const MISSING_CA_BUNDLE_REASON: &str = "MissingCaBundle";
/// Default key within a `tls.caBundleRef` ConfigMap when `key` is unset — the
/// conventional filename cert-manager and trust-manager emit CA bundles under.
/// Lives here (not in the controller) because the kubectl-plugin resolves the
/// same reference client-side and must agree on the default (centralize-config).
pub const DEFAULT_CA_BUNDLE_KEY: &str = "ca.crt";

/// `SnapshotPolicy` condition recording whether every repository the policy
/// targets is `Ready`. Set `False` (with [`REPOSITORY_NOT_READY_REASON`]) when
/// at least one referenced `Repository`/`ClusterRepository` is not `Ready`:
/// backups, retention, adoption and verification against the not-ready
/// subset are deferred (the ready subset keeps processing), and nothing about
/// the policy's phase-less surface would otherwise say so — the silent-wedge
/// shape of #359 for the recipe kind. Structural
/// ([`crate::gates::POLICY_REPOSITORY_NOT_READY_GATE`]): a repository that
/// never recovers never self-heals this condition.
pub const REPOSITORIES_READY_CONDITION: &str = "RepositoriesReady";
/// `reason` for [`REPOSITORIES_READY_CONDITION`] = `False` — the same string
/// the `Snapshot` reconciler stamps on a child parked behind a not-Ready
/// repository (one string, both surfaces; the controller re-exports it).
pub const REPOSITORY_NOT_READY_REASON: &str = "RepositoryNotReady";
/// A restore (or one populator claim) whose mover could not reach the
/// repository is waiting to run again (#813).
pub const AWAITING_REPOSITORY_RETRY_REASON: &str = "AwaitingRepositoryRetry";
/// A restore (or one populator claim) gave up retrying after a repository
/// outage: `repositoryRetry.maxAttempts` or `.within` was reached (#813).
pub const REPOSITORY_RETRIES_EXHAUSTED_REASON: &str = "RepositoryRetriesExhausted";

/// `reason` stamped on work held because its `Repository`/`ClusterRepository`
/// has `spec.suspend: true` (#689): a `Snapshot`/`Restore` parked `Pending`, a
/// `Maintenance`/`RepositoryReplication`/`SnapshotReplication` waiting, a
/// `SnapshotPolicy` whose every repository is suspended. Distinct from
/// [`REPOSITORY_NOT_READY_REASON`] on purpose: a suspended repository is a
/// deliberate pause (its `status.phase` can still read `Ready`), not a fault,
/// and the fix is "unsuspend", not "repair the backend". Held work resumes on
/// its own once the repository is unsuspended.
pub const REPOSITORY_SUSPENDED_REASON: &str = "RepositorySuspended";

/// `SnapshotSchedule` condition recording whether a fired slot minted its full
/// members × repositories fan-out. `True` (with [`FANOUT_TOO_LARGE_REASON`])
/// = the cross-product exceeded the fan-out cap and the slot was SKIPPED — and
/// it will keep skipping every slot until the selector is narrowed or the
/// repository list shrunk, which is squarely "needs a human". Structural
/// ([`crate::gates::SCHEDULE_FANOUT_CAPPED_GATE`], promoted here by the #368
/// M10 gates/doctor checklist from a controller-internal condition).
pub const SCHEDULE_FANOUT_CAPPED_CONDITION: &str = "FanoutCapped";
/// `reason` for [`SCHEDULE_FANOUT_CAPPED_CONDITION`] = `True`.
pub const FANOUT_TOO_LARGE_REASON: &str = "FanoutTooLarge";

/// `Snapshot` condition recording whether the backup's DIRECT source PVC
/// (`spec.sources[].pvc`) exists. Set `False` (with
/// [`SOURCE_PVC_MISSING_REASON`]) when the PVC named by the recipe is absent
/// at launch time: the backup parks (`phase: Pending`) and, after the
/// controller's deadline, fails terminally — a PVC that never reappears never
/// self-heals, the silent-wedge shape of #359. Structural
/// ([`crate::gates::SOURCE_PVC_MISSING_GATE`]); only the direct source PVC
/// earns this gate — a vanished operator-staged claim is a restage race and
/// stays a transient retry.
pub const SOURCE_PVC_AVAILABLE_CONDITION: &str = "SourcePvcAvailable";
/// `reason`/Event reason for [`SOURCE_PVC_AVAILABLE_CONDITION`] = `False`.
pub const SOURCE_PVC_MISSING_REASON: &str = "SourcePvcMissing";

/// `Snapshot`/`Restore` condition recording whether the mover's securityContext
/// could be RESOLVED at all — the hold, as opposed to the advisory
/// `SecurityContextInherited` report of what inheritance achieved on a run that
/// still went ahead.
///
/// Set `False` (with [`INHERIT_SOURCE_MISSING_REASON`]) when
/// `mover.inheritSecurityContextFrom` names a live-pod source that resolved
/// NOTHING — no pod matched the selector, the named container is absent, or the
/// matched pod sets neither a container nor a pod-level context — AND the recipe
/// pins no fallback identity. The run parks at `phase: Pending` on the slow
/// structural cadence rather than being backed up (or restored) as the wrong UID.
///
/// Deliberately its OWN condition rather than a reason on
/// `SecurityContextInherited`: that condition is advisory and carries five
/// unregistered reasons, and registering one of them would make
/// `kubectl kopiur doctor` classify the other four as "the operator is newer than
/// the plugin" (its `first_gate` reports a registered condition+status whose
/// reason matches no row as UNREGISTERED). A separate condition keeps the hold
/// visible to `doctor` and the advisory report advisory.
/// Structural ([`crate::gates::INHERIT_SOURCE_MISSING_GATE`]).
pub const SECURITY_CONTEXT_RESOLVED_CONDITION: &str = "SecurityContextResolved";
/// `reason`/Event reason for [`SECURITY_CONTEXT_RESOLVED_CONDITION`] = `False`:
/// a live-pod `mover.inheritSecurityContextFrom` resolved no securityContext and
/// the recipe pins no fallback `runAsUser` to proceed on. Clears when the
/// workload comes up, the selector is corrected, or an explicit
/// `mover.securityContext.runAsUser` is set.
pub const INHERIT_SOURCE_MISSING_REASON: &str = "InheritSourceMissing";
/// `reason` for [`SECURITY_CONTEXT_RESOLVED_CONDITION`] = `True`: the hold above
/// has CLEARED — the workload came back, the selector was corrected, or an
/// explicit `runAsUser` was pinned — and the run is proceeding.
///
/// Written only when a non-`True` condition is already standing, so a run that
/// was never held stays byte-identical and cannot hot-loop. Healing matters as
/// much as holding: `kubectl kopiur doctor` suppresses a stale gate only on a
/// TERMINAL phase, so a `Running` Snapshot still carrying the `False` would be
/// reported as "blocked … will wait forever" for the whole mover run — the exact
/// inverse of the false diagnosis this condition exists to prevent.
/// [`crate::gates::StructuralGate::trips`] requires the blocked status, so a
/// `True` matches no row and can never be read as an unregistered trip.
pub const INHERIT_SOURCE_RESOLVED_REASON: &str = "InheritSourceResolved";

/// Condition recording whether this run holds a slot in its repository's
/// mover-Job pool (`spec.concurrency.maxConcurrentJobs`). `False` with
/// [`WAITING_FOR_SLOT_REASON`] means the run is parked at `phase: Pending`
/// because the pool is full; `True` with [`SLOT_ACQUIRED_REASON`] means it was
/// admitted and its Job launched.
///
/// **Written by exactly three kinds — `Snapshot`, `RepositoryReplication` and
/// `SnapshotReplication` — and each carries BOTH arms.** Those are the run kinds
/// the gate can hold, so each can be parked at `False` and later healed to
/// `True`.
///
/// **A `Restore` never carries this condition at all**, in either arm. A restore
/// is a recovery in progress, so it is ALWAYS admitted — holding one behind a
/// queue of routine backups is exactly backwards. Its mover Job is still
/// labelled into the pool and still COUNTS against the cap (so a restore
/// displaces backups rather than adding to them), but the restore reconciler
/// never consults the gate and writes no slot condition of its own.
///
/// **Deliberately NOT a [`crate::gates::StructuralGate`].** The registry's
/// contract (see the `gates` module doc) is "blocked on something only a human
/// can change" — a park that never self-heals. This one always does: the pool
/// drains as in-flight Jobs finish, and the parked run is admitted on a later
/// pass with no human action at all. Registering it would make `kubectl kopiur
/// doctor` report a wedge every time a busy repository is merely doing its job,
/// which is the exact inverse of the false-green defect the registry exists to
/// prevent. A pool that never drains is a *stuck Job* problem, and doctor's
/// existing stuck/failure checks are what surface that.
pub const REPOSITORY_SLOT_AVAILABLE_CONDITION: &str = "RepositorySlotAvailable";
/// `reason` for [`REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `False`: the
/// repository's mover-Job pool is at its cap and this run is queued behind it.
pub const WAITING_FOR_SLOT_REASON: &str = "WaitingForSlot";
/// `reason` for [`REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `True`: this run holds
/// a slot in the repository's mover-Job pool (or the pool is uncapped).
pub const SLOT_ACQUIRED_REASON: &str = "SlotAcquired";

/// `SnapshotSchedule` condition recording that `concurrencyPolicy: Replace` is
/// holding a due slot because the run it would replace is itself parked behind
/// its repository's mover-Job concurrency cap
/// ([`REPOSITORY_SLOT_AVAILABLE_CONDITION`] = `False`). Cancelling a queued run
/// frees no capacity and the replacement would re-queue behind it, so `Replace`
/// degrades to `Forbid`-like waiting until the pool drains.
///
/// Deliberately **not** a registered structural gate
/// ([`crate::gates::STRUCTURAL_GATES`]): unlike `ScheduleRunnable=False`, this
/// state needs no human — it clears by itself the moment a slot frees up. It
/// exists so the wait is visible in `status` and so the accompanying Normal
/// event fires once on entering the hold rather than on every requeue.
pub const SCHEDULE_REPLACEMENT_HELD_CONDITION: &str = "ReplacementHeld";
/// `reason`/Event reason for [`SCHEDULE_REPLACEMENT_HELD_CONDITION`] = `True`.
pub const WAITING_FOR_REPOSITORY_SLOT_REASON: &str = "WaitingForRepositorySlot";
/// `reason` for [`SCHEDULE_REPLACEMENT_HELD_CONDITION`] = `False` (not held).
pub const REPLACEMENT_NOT_HELD_REASON: &str = "ReplacementNotHeld";

/// `SnapshotSchedule` condition recording that `concurrencyPolicy: Forbid` (or
/// `Replace`) is holding a due slot because a run this schedule did NOT start —
/// a manual `kubectl kopiur snapshot now`, another schedule's run, or a
/// hand-written `Snapshot` — is still in flight for one of the slot's target
/// policies (#584). The slot fires once that run finishes; `Replace` never
/// cancels a run it does not own.
///
/// Deliberately **not** a registered structural gate: it needs no human and
/// clears on its own. It exists so the wait is visible in `status`, and so the
/// accompanying Normal event fires once on entering the hold.
pub const SCHEDULE_HELD_BY_OTHER_RUN_CONDITION: &str = "HeldByOtherRun";
/// `reason`/Event reason for [`SCHEDULE_HELD_BY_OTHER_RUN_CONDITION`] = `True`.
pub const OTHER_RUN_ACTIVE_REASON: &str = "OtherRunActive";
/// `reason` for [`SCHEDULE_HELD_BY_OTHER_RUN_CONDITION`] = `False` (not held).
pub const NO_OTHER_RUN_ACTIVE_REASON: &str = "NoOtherRunActive";

/// `Restore` condition recording whether the object this restore's repository
/// is DERIVED from exists. Set `False` (with
/// [`RESTORE_REFERENT_MISSING_REASON`]) when the readiness gate cannot even
/// look up the repository because a referent is absent: the explicit
/// `spec.repository` object itself, or the `source.fromPolicy` `SnapshotPolicy`
/// the repository ref is read from (issue #393).
///
/// Its own condition rather than the `Ready` one: the registry's coarse
/// [`crate::gates::StructuralGate::trips`] filter keys on condition+polarity,
/// so registering a `Ready=False` row would make every unrelated `Ready=False`
/// reason on a `Snapshot`/`Restore` read as an unknown gate from a newer
/// operator. Only this gate ever writes this condition, so it cannot misfire.
///
/// Structural ([`crate::gates::RESTORE_REFERENT_MISSING_GATE`]): a referent
/// that is never created never self-heals, and while it is missing the restore
/// sits at `phase: Pending` with its `policy.waitTimeout` window deliberately
/// NOT started — the phase-invisible park shape of #359.
pub const RESTORE_REFERENT_AVAILABLE_CONDITION: &str = "ReferentAvailable";
/// `reason`/Event reason for [`RESTORE_REFERENT_AVAILABLE_CONDITION`] =
/// `False`. Distinct from [`REPOSITORY_NOT_READY_REASON`] on purpose: that one
/// means "the repository object exists and its backend is unreachable", which
/// would be a lie for a `SnapshotPolicy` that was never applied.
pub const RESTORE_REFERENT_MISSING_REASON: &str = "RestoreReferentMissing";
/// `reason` for [`RESTORE_REFERENT_AVAILABLE_CONDITION`] = `True`: the referent
/// appeared on a later pass (the clear-side counterpart of
/// [`RESTORE_REFERENT_MISSING_REASON`]; controller-internal remediation copy,
/// like the `Snapshot` gate's `SourcePvcFound`). Written ONLY when the
/// condition already exists — the healthy wire never grows the condition.
pub const RESTORE_REFERENT_FOUND_REASON: &str = "RestoreReferentFound";

/// `Snapshot` condition: this deletion is HELD by the mass-deletion breaker
/// (`Repository`/`ClusterRepository` `spec.deletionProtection.threshold`)
/// until acknowledged via [`ALLOW_MASS_DELETION_ANNOTATION`] on the
/// repository.
pub const DELETION_HELD_CONDITION: &str = "DeletionHeld";
/// `reason` for [`DELETION_HELD_CONDITION`] = `True`.
pub const MASS_DELETION_BREAKER_REASON: &str = "MassDeletionBreaker";

/// `Repository`/`ClusterRepository` condition reporting the state of
/// `spec.seed` — initializing a brand-new repository from an existing replica
/// (issue #380).
///
/// `True` means the repository holds its seeded content (reason
/// [`SEEDED_REASON`]) or never needed seeding because it was already
/// initialized (reason [`ALREADY_INITIALIZED_REASON`]). `False` means the seed
/// is in flight ([`SEEDING_REASON`]), parked on a source that is not usable yet
/// ([`WAITING_FOR_SEED_SOURCE_REASON`]) or on a workload-identity conflict
/// between the two backends ([`SEED_SOURCE_AUTH_CONFLICT_REASON`]), or failed
/// (the mover's failure class).
///
/// Wire-visible: GitOps health checks, `kubectl kopiur status`/`doctor` and
/// user automation read it, so it lives in `kopiur-api` beside the other
/// contract strings rather than controller-side.
pub const SEEDED_CONDITION: &str = "Seeded";
/// `reason` for [`SEEDED_CONDITION`] = `True` when this repository's content
/// was actually copied in from `spec.seed.from`.
pub const SEEDED_REASON: &str = "Seeded";
/// `reason` for [`SEEDED_CONDITION`] = `True` when `spec.seed` was a standing
/// no-op: the repository was already initialized, so nothing was copied. This
/// is the steady state of a seed block left in a GitOps manifest forever.
pub const ALREADY_INITIALIZED_REASON: &str = "AlreadyInitialized";
/// `reason` for [`SEEDED_CONDITION`] = `False` while the seeding bootstrap Job
/// is in flight. Bounded by `spec.seed.failurePolicy` (default 24h), but a seed
/// legitimately runs for hours, so anything reporting on a repository must be
/// able to say "seeding" rather than "stuck".
pub const SEEDING_REASON: &str = "Seeding";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a migrate-mode seed is
/// parked because its source `Repository`/`ClusterRepository` is not `Ready`
/// (or does not exist). The repository stays `Pending` and re-checks until the
/// source comes up — an out-of-band change nothing in kopiur can make.
pub const WAITING_FOR_SEED_SOURCE_REASON: &str = "WaitingForSeedSource";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a migrate-mode seed's
/// LOCAL backend and its resolved SOURCE repository disagree on workload
/// identity: one seeding pod runs as exactly one ServiceAccount, so one of the
/// two backends would authenticate as the wrong identity (or not at all).
///
/// The blob arm of this rule is an admission rejection
/// (`validate_replication_auth`, reached through `validate_seed_blob_source`),
/// but admission cannot follow a `seed.from.repository` reference to the source
/// CR's backend — so the migrate arm is a controller-side park instead, and it
/// needs its own reason for `kubectl kopiur doctor` to explain rather than
/// misreport it.
pub const SEED_SOURCE_AUTH_CONFLICT_REASON: &str = "SeedSourceAuthConflict";

// The FAILURE reasons for [`SEEDED_CONDITION`] = `False`. Each is byte-identical
// to the sentinel `kopia_error_class` the seeding mover writes
// (`kopiur_mover::bootstrap::SEED_*_CLASS`) — one vocabulary across the mover's
// result, the condition, the Warning Event and the CLI. They live HERE, not in
// the mover, because `gates.rs` registers them and `kopiur-api` cannot depend on
// `kopiur-mover`; the equality is pinned by the controller's
// `io::tests::every_seed_class_maps_to_a_typed_failure_and_routes_by_retryability`,
// which is the one crate that sees both sides.
//
// Registering ALL of them matters: a `Seeded=False` reason with no registry row
// trips `StructuralGate::trips` but matches no row, and `kubectl kopiur doctor`
// then reports it as "the operator is newer than the plugin" — a false diagnosis
// in exactly the disaster-recovery flow these reasons exist for.

/// `reason` for [`SEEDED_CONDITION`] = `False` when the seed SOURCE answered but
/// holds no kopia repository (a mis-pointed bucket/prefix, or a mirror that was
/// never written). Retried automatically.
pub const SEED_SOURCE_NOT_FOUND_REASON: &str = "SeedSourceNotFound";
/// `reason` for [`SEEDED_CONDITION`] = `False` when the seed source IS a kopia
/// repository but holds zero snapshots and `spec.seed.allowEmptySource` is
/// `false`. Retried automatically, so a mirror that fills up later seeds itself.
pub const SEED_SOURCE_EMPTY_REASON: &str = "SeedSourceEmpty";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a migrate-mode seed's
/// post-verify found snapshots missing at the destination (`kopia snapshot
/// migrate` exits 0 on a per-source failure, so the destination listing is the
/// only honest success signal). The next attempt resumes the copy.
pub const SEED_INCOMPLETE_REASON: &str = "SeedIncomplete";
/// `reason` for [`SEEDED_CONDITION`] = `False` when a seed was armed and the
/// repository ended the bootstrap holding ZERO snapshots — an attempt that
/// initialized the backend and then died. The next attempt resumes the copy;
/// nothing at the backend should be deleted.
pub const SEED_LEFT_EMPTY_REASON: &str = "SeedLeftEmpty";
/// `reason` for [`SEEDED_CONDITION`] = `False` when the running mover image
/// predates `spec.seed`: it dropped the unknown field, fell into the create
/// fallback, and initialized an EMPTY repository. Terminal — only an image
/// upgrade changes it.
pub const SEED_MOVER_TOO_OLD_REASON: &str = "MoverImageTooOldForSeed";

/// Every `Seeded=False` reason that means "the last seed attempt FAILED", as
/// opposed to the park/progress reasons ([`WAITING_FOR_SEED_SOURCE_REASON`],
/// [`SEEDING_REASON`]).
///
/// Exists so a writer can ask "has a previous attempt already recorded a
/// failure here?" without restating the list — the seeding-progress writer uses
/// it to leave a recorded failure standing rather than overwriting it with
/// `Seeding` on every ~2-minute retry, which would make every retry cycle a
/// fresh status transition (and so a fresh Event and metric increment).
pub const SEED_FAILURE_REASONS: &[&str] = &[
    SEED_SOURCE_NOT_FOUND_REASON,
    SEED_SOURCE_EMPTY_REASON,
    SEED_INCOMPLETE_REASON,
    SEED_LEFT_EMPTY_REASON,
    SEED_MOVER_TOO_OLD_REASON,
];

/// Default kopia **content** cache budget, as a percentage of the mover cache
/// volume's `capacity`, applied when a `capacity` is known and no content budget
/// is set (#613). See [`MAX_CACHE_BUDGET_PERCENT`] for why the defaults leave
/// headroom.
pub const DEFAULT_CONTENT_CACHE_PERCENT: u32 = 60;

/// Default kopia **metadata** cache budget, as a percentage of the mover cache
/// volume's `capacity`, applied when a `capacity` is known and no metadata budget
/// is set (#613).
pub const DEFAULT_METADATA_CACHE_PERCENT: u32 = 15;

/// The most of a cache volume's `capacity` the content + metadata budgets may
/// claim together (#613).
///
/// kopia's cache budgets are SOFT limits: kopia only evicts down to them on its
/// periodic cache sweep, so between sweeps a busy run writes past them. kopia
/// also keeps more than the two caches on that volume (the repository config,
/// logs, blob-list and index caches). Budgets summing to 100% therefore fill the
/// volume and fail the snapshot with `no space left on device` — the bug in
/// #613. Capping the sum at 90% (and defaulting to 60% + 15% = 75%) keeps that
/// overshoot on the volume.
pub const MAX_CACHE_BUDGET_PERCENT: u32 = 90;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_version_is_group_slash_version() {
        // The duplicated literal must never drift from the canonical pair.
        assert_eq!(API_VERSION, format!("{}/{}", crate::GROUP, crate::VERSION));
    }

    #[test]
    fn well_known_strings_are_group_prefixed() {
        // Finalizers/labels/annotations on the kopiur API surface live under the
        // API group domain; a typo'd prefix would silently break selectors.
        for s in [
            SNAPSHOT_CLEANUP_FINALIZER,
            SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
            ORIGIN_LABEL,
            SNAPSHOT_ID_LABEL,
            REPOSITORY_UID_LABEL,
            CONFIG_LABEL,
            REPLICATION_LABEL,
            SCHEDULE_LABEL,
            SNAPSHOT_REPLICATION_LABEL,
            GROUP_LABEL,
            OP_LABEL,
            SESSION_LABEL,
            SESSION_REPO_LABEL,
            SESSION_CREDS_LABEL,
            SESSION_SNAPSHOT_ANNOTATION,
            SESSION_CREDS_REFUSED_ANNOTATION,
            RUN_REQUESTED_ANNOTATION,
            RUN_MODE_ANNOTATION,
            ALLOW_IDENTITY_CHANGE_ANNOTATION,
            PRUNED_BY_ANNOTATION,
            ALLOW_MASS_DELETION_ANNOTATION,
            ALLOW_REINITIALIZE_ANNOTATION,
            PRIVILEGED_MOVERS_ANNOTATION,
            CATALOG_SCAN_REQUESTED_ANNOTATION,
            CACHE_RESET_REQUESTED_ANNOTATION,
            REPO_POOL_LABEL,
        ] {
            assert!(s.starts_with(crate::GROUP), "{s} must be group-prefixed");
        }
    }

    #[test]
    fn effective_max_concurrent_jobs_truth_table() {
        use crate::common::ConcurrencySpec;

        let cap = |n: Option<u32>| {
            effective_max_concurrent_jobs(Some(&ConcurrencySpec {
                max_concurrent_jobs: n,
                max_concurrent_delete_jobs: None,
            }))
            .map(|v| v.get())
        };

        // All three spellings of "unlimited" collapse to the same `None`: no
        // `concurrency` block, a block with no field, and an explicit `0`.
        assert_eq!(effective_max_concurrent_jobs(None), None);
        assert_eq!(cap(None), None);
        assert_eq!(cap(Some(0)), None);

        // A positive value is the cap, verbatim — 1 (fully serialized) included.
        assert_eq!(cap(Some(1)), Some(1));
        assert_eq!(cap(Some(4)), Some(4));
        assert_eq!(cap(Some(1000)), Some(1000));
        assert_eq!(cap(Some(u32::MAX)), Some(u32::MAX as usize));
    }

    #[test]
    fn the_slot_condition_is_deliberately_not_a_structural_gate() {
        // A parked-for-a-slot run self-heals as the pool drains, so registering it
        // would make `doctor` cry wedge over a merely busy repository — the inverse
        // of the false-green defect the registry exists for. Pinned so a later
        // "every condition should be a gate" tidy-up has to read the reasoning.
        assert!(
            !crate::gates::STRUCTURAL_GATES
                .iter()
                .any(|g| g.condition == REPOSITORY_SLOT_AVAILABLE_CONDITION),
            "RepositorySlotAvailable must not be a structural gate: it self-heals"
        );
    }
}
