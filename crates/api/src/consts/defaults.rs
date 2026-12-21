//! Documented API defaults, admission floors, and the `effective_*` resolvers
//! that apply them (health probe, catalog cadence, concurrency, deletion
//! breaker, stream timeout, cache budgets).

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
///     effective_max_concurrent_jobs(Some(&ConcurrencySpec { max_concurrent_jobs: None, ..Default::default() })),
///     None,
/// );
/// assert_eq!(
///     effective_max_concurrent_jobs(Some(&ConcurrencySpec { max_concurrent_jobs: Some(0), ..Default::default() })),
///     None,
/// );
/// // A positive value caps the pool.
/// assert_eq!(
///     effective_max_concurrent_jobs(Some(&ConcurrencySpec { max_concurrent_jobs: Some(3), ..Default::default() }))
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
/// apiserver truncates.) Every generated Job name is capped to this, including
/// a `Restore`'s mover Job, which since #887 is the Restore name only when that
/// fits and a truncated-and-hashed form of it otherwise. The CLI and console
/// also bound the DEFAULT `Restore`/`Snapshot` names they derive to it
/// ([`crate::naming::bounded_default_name`]).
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

/// The per-repository verification cap when
/// `concurrency.maxConcurrentVerifyJobs` is absent: four verify Jobs at once
/// (issue #892). See [`effective_max_concurrent_verify_jobs`].
pub const DEFAULT_MAX_CONCURRENT_VERIFY_JOBS: std::num::NonZeroUsize =
    std::num::NonZeroUsize::MIN.saturating_add(3);

/// The effective per-repository cap on live verification Jobs (quick and deep
/// share it): `concurrency.maxConcurrentVerifyJobs` when positive,
/// [`DEFAULT_MAX_CONCURRENT_VERIFY_JOBS`] (4) when absent, and `None`
/// (unlimited) for an explicit `0`.
///
/// Unlike [`effective_max_concurrent_jobs`], absent is NOT unlimited: each
/// verify lists the whole repository, so an unbounded fleet of policies on one
/// repository is the self-feeding slowdown of issue #892. `0` stays available
/// as the explicit opt-out.
///
/// ```
/// use kopiur_api::common::ConcurrencySpec;
/// use kopiur_api::consts::effective_max_concurrent_verify_jobs;
///
/// assert_eq!(effective_max_concurrent_verify_jobs(None).map(|n| n.get()), Some(4));
/// let zero = ConcurrencySpec { max_concurrent_verify_jobs: Some(0), ..Default::default() };
/// assert_eq!(effective_max_concurrent_verify_jobs(Some(&zero)), None);
/// let two = ConcurrencySpec { max_concurrent_verify_jobs: Some(2), ..Default::default() };
/// assert_eq!(effective_max_concurrent_verify_jobs(Some(&two)).map(|n| n.get()), Some(2));
/// ```
pub fn effective_max_concurrent_verify_jobs(
    spec: Option<&crate::common::ConcurrencySpec>,
) -> Option<std::num::NonZeroUsize> {
    match spec.and_then(|c| c.max_concurrent_verify_jobs) {
        None => Some(DEFAULT_MAX_CONCURRENT_VERIFY_JOBS),
        Some(n) => std::num::NonZeroUsize::new(n as usize),
    }
}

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
