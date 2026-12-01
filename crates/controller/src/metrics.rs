//! Controller metrics (ADR §4.13 / §4.10).
//!
//! Instrumented **once** against the OpenTelemetry metrics API and fanned out to
//! two readers by [`kopiur_telemetry::MetricsProvider`]: an always-on Prometheus
//! exporter (the `/metrics` pull endpoint + `ServiceMonitor`) and — when
//! `OTEL_EXPORTER_OTLP_ENDPOINT` is set — an OTLP push reader. Recording a value
//! updates both; there is no double instrumentation.
//!
//! Every metric is under the `kopiur_` namespace. The Prometheus exporter
//! applies the usual OTel→Prometheus conventions, so a `u64_counter` named
//! `kopiur_controller_reconciliations` is exported as
//! `kopiur_controller_reconciliations_total`. The `/metrics` text is rendered by
//! [`Metrics::gather`]; the HTTP server lives in `lib.rs`.
//!
//! [`Metrics`] is cloned into the shared [`crate::context::Context`]; the
//! OpenTelemetry instruments and the provider are internally reference-counted,
//! so clones share state.

use std::sync::Arc;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Gauge, Histogram};

use kube::ResourceExt;
use kube::runtime::reflector::Store;

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::repository::CatalogCoverage;
use kopiur_api::{
    ClusterRepository, PhaseLabel, Repository, Restore, Snapshot, SnapshotPhase, SnapshotStats,
};
use kopiur_telemetry::MetricsProvider;

use crate::consts::{DELETION_HELD_CONDITION, SNAPSHOT_CLEANUP_FINALIZER};

/// Resident set size (RSS) of the current process in bytes, read from Linux
/// `/proc/self/statm` (field 2 is the resident page count). Returns `None` off
/// Linux or on any read/parse failure, so the gauge is simply absent rather than
/// fabricated — telemetry is non-critical.
fn resident_memory_bytes() -> Option<i64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: i64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` is a pure lookup with no preconditions or side effects.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (page_size > 0).then(|| resident_pages.saturating_mul(page_size))
}

/// All controller metrics, sharing one meter provider + Prometheus registry.
#[derive(Clone)]
pub struct Metrics {
    provider: Arc<MetricsProvider>,

    // Reconcile loop (kube-rs standard).
    reconciliations: Counter<u64>,
    reconcile_errors: Counter<u64>,
    reconcile_duration: Histogram<f64>,
    failure_events_dropped: Counter<u64>,

    // Kube client + watch plumbing (issue #382: the apiserver load had to be
    // attributed from the apiserver's own metrics; these make it self-reported).
    kube_client_requests: Counter<u64>,
    watcher_restarts: Counter<u64>,

    // Snapshot business metrics.
    //
    // Per-resource phase (`kopiur_resource_phase`), the per-Snapshot
    // size/files/duration/last-success gauges, and the per-policy
    // consecutive-failures/live-count/gated gauges are NOT held here: they are
    // store-backed i64 *observable* gauges registered in
    // [`Metrics::register_resource_observers`], whose callbacks enumerate the
    // controllers' reflector stores at collection time. A series exists iff its CR
    // does — the callback is the sole source of truth per collection cycle, so an
    // attribute set it doesn't observe is simply absent from that cycle's point
    // set, and a deleted CR's series genuinely disappears from `/metrics` (the
    // #172/#175 fix; a sync gauge could only zero a series, never remove it).
    backup_verified_timestamp: Gauge<i64>,
    snapshots_completed: Counter<u64>,
    snapshot_deletion_failures: Counter<u64>,
    orphaned_snapshots: Counter<u64>,
    snapshot_deletions: Counter<u64>,
    snapshots_cascade_retained: Counter<u64>,
    snapshots_policy_cascade_retained: Counter<u64>,
    policy_cascade_children_deleted: Counter<u64>,
    snapshot_delete_batch_jobs: Counter<u64>,
    replication_runs: Counter<u64>,
    snapshot_delete_batch_members: Counter<u64>,
    work_spec_cms_swept: Counter<u64>,
    projected_secrets_swept: Counter<u64>,
    creds_secrets_reaped: Counter<u64>,
    restore_repository_retries: Counter<u64>,
    projected_secrets_live: Gauge<i64>,
    group_snapshots_live: Gauge<i64>,
    snapshots_adopted: Counter<u64>,
    schedule_backups_created: Counter<u64>,
    secrets_projected: Counter<u64>,
    backups_refused: Counter<u64>,
    health_probe_failures: Counter<u64>,
    breaker_trips: Counter<u64>,
    repository_seeds: Counter<u64>,

    // Repository business metrics.
    repo_size_bytes: Gauge<i64>,
    repo_snapshot_count: Gauge<i64>,
    repo_discovered_backups: Gauge<i64>,
    repo_foreign_snapshots: Gauge<i64>,
    repo_maintenance_configured: Gauge<i64>,

    // Restore + maintenance.
    restore_duration_seconds: Gauge<i64>,
    maintenance_reclaimed_bytes: Gauge<i64>,

    // Leader election. #319 was invisible on /metrics — it could only be found
    // by grepping logs — so the election now reports its own health.
    leader_is_leader: Gauge<i64>,
    leader_transitions: Counter<u64>,
    leader_renew_failures: Counter<u64>,
    leader_renew_duration: Histogram<f64>,
}

/// Which replication kind a run outcome belongs to, as the `kind` label of
/// `kopiur_replication_runs_total`. An exhaustive, closed set (the type-safety
/// thesis): [`Metrics::inc_replication_run`] takes this enum, never a free
/// string, so a third replication kind cannot mint an unbounded label value —
/// and it doubles as the discriminant the shared
/// [`crate::replication_run`] plumbing matches on for Job labels and names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationKind {
    /// `RepositoryReplication` — blob-level `kopia repository sync-to`.
    Repository,
    /// `SnapshotReplication` — logical `kopia snapshot migrate`.
    Snapshot,
}

impl ReplicationKind {
    /// The `kind` label value (the CR kind verbatim, so a PromQL selector reads
    /// the same as `kubectl get`).
    pub fn as_str(self) -> &'static str {
        match self {
            ReplicationKind::Repository => "RepositoryReplication",
            ReplicationKind::Snapshot => "SnapshotReplication",
        }
    }
}

/// What asked for a replication run, as the `trigger` label of
/// `kopiur_replication_runs_total`. Closed set, like every other label type
/// here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationRunTrigger {
    /// A scheduled slot (cron + jitter).
    Cron,
    /// An out-of-band `run-requested` annotation.
    Manual,
}

impl ReplicationRunTrigger {
    /// The `trigger` label value; also the value stamped on the mover Job's
    /// `run-trigger` annotation, so the two can never drift.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplicationRunTrigger::Cron => "cron",
            ReplicationRunTrigger::Manual => "manual",
        }
    }

    /// Parse a stamped `run-trigger` annotation value; `None` for anything this
    /// build does not recognize (the caller decides how to degrade).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cron" => Some(ReplicationRunTrigger::Cron),
            "manual" => Some(ReplicationRunTrigger::Manual),
            _ => None,
        }
    }
}

/// How a replication run ended, as the `outcome` label of
/// `kopiur_replication_runs_total`. Only TERMINAL outcomes exist here: a run
/// still in flight is not counted at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationRunOutcome {
    /// The mover Job completed.
    Succeeded,
    /// The mover Job failed.
    Failed,
}

impl ReplicationRunOutcome {
    /// The `outcome` label value; also the value stamped on the counted Job's
    /// `run-counted` annotation.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplicationRunOutcome::Succeeded => "succeeded",
            ReplicationRunOutcome::Failed => "failed",
        }
    }
}

/// Outcome of a `Snapshot`'s finalizer resolving its kopia snapshot lifecycle,
/// as recorded by `kopiur_snapshot_deletions`. An exhaustive, closed set (the
/// type-safety thesis): [`Metrics::inc_snapshot_deletion`] takes this enum,
/// never a free string, so a new outcome can't silently mint an unbounded
/// label value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotDeletionOutcome {
    /// The kopia snapshot was deleted (single or batch Job succeeded).
    Deleted,
    /// The kopia snapshot was kept (`deletionPolicy: Retain`, or an operator
    /// prune that resolved to `Retain`).
    Retained,
    /// The `Snapshot` CR was removed without touching the kopia snapshot
    /// (`deletionPolicy: Orphan`, or the skip-snapshot-cleanup annotation).
    Orphaned,
    /// Retained specifically because the schedule-deletion cascade guard fired
    /// (owning `SnapshotSchedule` gone/replaced, `onScheduleDelete: Retain`).
    /// Prefer [`Metrics::inc_snapshot_cascade_retained`] over passing this
    /// variant to `inc_snapshot_deletion` directly — it also bumps the
    /// narrower `kopiur_snapshots_cascade_retained` counter in one place.
    CascadeRetained,
    /// Retained specifically because the policy-deletion cascade fired
    /// (`pruned-by: policy-cascade` with the Snapshot's own effective
    /// `deletionPolicy: Delete`). Prefer
    /// [`Metrics::inc_snapshot_policy_cascade_retained`] over passing this
    /// variant to `inc_snapshot_deletion` directly — it also bumps the
    /// narrower `kopiur_snapshots_policy_cascade_retained` counter in one place.
    PolicyCascadeRetained,
}

impl SnapshotDeletionOutcome {
    /// The `outcome` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotDeletionOutcome::Deleted => "deleted",
            SnapshotDeletionOutcome::Retained => "retained",
            SnapshotDeletionOutcome::Orphaned => "orphaned",
            SnapshotDeletionOutcome::CascadeRetained => "cascade_retained",
            SnapshotDeletionOutcome::PolicyCascadeRetained => "policy_cascade_retained",
        }
    }
}

/// The `outcome` label value for `kopiur_repository_seed_total` (issue #380):
/// what a `spec.seed` did on one bootstrap. An exhaustive, closed set (the
/// type-safety thesis): [`Metrics::inc_repository_seed`] takes this enum, never
/// a free string, so a new outcome can't silently mint an unbounded label
/// value. The companion `mode` label is closed on the API side already
/// ([`kopiur_api::seed::SeedMode::as_str`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedOutcomeLabel {
    /// Data was copied into this repository (`Seeded=True` reason `Seeded`).
    Seeded,
    /// The standing no-op: the repository was already initialized, so nothing
    /// was copied (`Seeded=True` reason `AlreadyInitialized`). This is the
    /// steady state of a `spec.seed` left in a GitOps manifest forever, so it
    /// is counted separately — a fleet where every seed reports this is
    /// healthy, and one where a FRESH repository does is not.
    AlreadyInitialized,
    /// The seeding bootstrap failed; the repository is not `Ready`.
    Failed,
}

impl SeedOutcomeLabel {
    /// The `outcome` label value. Exhaustive.
    pub fn as_str(self) -> &'static str {
        match self {
            SeedOutcomeLabel::Seeded => "seeded",
            SeedOutcomeLabel::AlreadyInitialized => "already_initialized",
            SeedOutcomeLabel::Failed => "failed",
        }
    }
}

/// The `mode` label value for `kopiur_policy_cascade_children_deleted`: which
/// `SnapshotPolicy` deletion-cascade mode ([`kopiur_api::common::PolicyDeletePolicy`])
/// produced this action. Kept controller-local (mirroring
/// [`SnapshotDeletionOutcome`]) so the metric label is a closed set independent
/// of the API enum's wire representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCascadeMode {
    /// `PolicyDeletePolicy::Retain`: the child was stamped `pruned-by:
    /// policy-cascade` then deleted (its kopia snapshot is never touched).
    Retain,
    /// `PolicyDeletePolicy::Delete`: the child was bare-deleted, unstamped,
    /// classifying as an ordinary external deletion.
    Delete,
}

impl PolicyCascadeMode {
    /// The `mode` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyCascadeMode::Retain => "retain",
            PolicyCascadeMode::Delete => "delete",
        }
    }
}

/// Whole-Job outcome recorded by `kopiur_snapshot_delete_batch_jobs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchJobOutcome {
    /// Every member the Job targeted was deleted.
    Succeeded,
    /// At least one member failed (the Job's terminal `Failed` phase).
    Failed,
}

impl BatchJobOutcome {
    /// The `outcome` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            BatchJobOutcome::Succeeded => "succeeded",
            BatchJobOutcome::Failed => "failed",
        }
    }
}

/// Per-member outcome recorded by `kopiur_snapshot_delete_batch_members`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMemberOutcome {
    /// This member's kopia snapshot was deleted.
    Deleted,
    /// This member's delete failed; the Job kept going for the rest.
    Failed,
}

impl BatchMemberOutcome {
    /// The `outcome` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            BatchMemberOutcome::Deleted => "deleted",
            BatchMemberOutcome::Failed => "failed",
        }
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    /// Build the meter provider (Prometheus + optional OTLP) and every
    /// instrument. Infallible: a provider build failure degrades to an empty
    /// `/metrics` rather than crashing the controller (telemetry is non-critical).
    pub fn new() -> Self {
        let provider = MetricsProvider::new("kopiur-controller");
        let m = provider.meter();

        let reconciliations = m
            .u64_counter("kopiur_controller_reconciliations")
            .with_description("Total reconciliations per CRD kind.")
            .build();
        let reconcile_errors = m
            .u64_counter("kopiur_controller_reconcile_errors")
            .with_description("Total reconcile errors per CRD kind and error class.")
            .build();
        let failure_events_dropped = m
            .u64_counter("kopiur_controller_failure_events_dropped")
            .with_description(
                "Reconcile-failure Warning Events dropped instead of published, by cause \
                 (transport = API server unreachable; saturated = too many in-flight \
                 publishes; timeout = publish timed out). A burst usually means an API \
                 server outage.",
            )
            .build();
        let reconcile_duration = m
            .f64_histogram("kopiur_controller_reconcile_duration_seconds")
            .with_description("Reconcile duration in seconds per CRD kind.")
            .with_boundaries(vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0])
            .build();

        // --- kube client + watch plumbing (issue #382) ---
        let kube_client_requests = m
            .u64_counter("kopiur_kube_client_requests")
            .with_description(
                "HTTP requests the controller sends to the API server, by verb, group \
                 ('' = core, as in apiserver_request_total), kind (resource plural, plus \
                 '/subresource', or 'other'), and client (main = watches and reconcilers, \
                 exec = workloadExec, election = the leader Lease).",
            )
            .build();
        let watcher_restarts = m
            .u64_counter("kopiur_watcher_restarts")
            .with_description(
                "Watch errors on kopiur's own watch streams, by watched kind. Each error \
                 restarts the watch; a sustained rate means watch churn and extra LIST load.",
            )
            .build();

        // Process RSS, sampled at scrape time. The returned handle is a phantom
        // marker — the callback is retained by the meter provider — so it is built
        // and discarded. Surfaces the controller's footprint on `/metrics` and guards
        // the memory-reduction work (mimalloc, worker-thread cap, scoped/metadata
        // watches) against regressions. Bytes; absent off Linux.
        // Bytes are in the name (matching kopiur_snapshot_size_bytes etc.) with no
        // `with_unit` — the Prometheus exporter appends a unit suffix, which would
        // otherwise produce a doubled `..._bytes_bytes`.
        let _ = m
            .i64_observable_gauge("kopiur_process_resident_memory_bytes")
            .with_description("Resident set size (RSS) of the controller process, in bytes.")
            .with_callback(|observer| {
                if let Some(rss) = resident_memory_bytes() {
                    observer.observe(rss, &[]);
                }
            })
            .build();

        // --- leader election ---
        //
        // Issue #319 (the controller abdicating ~15×/day off ordinary API
        // latency) was diagnosable only by grepping logs for "abdicating": there
        // was no /metrics signal at all. `leader_renew_duration` is the one that
        // would have shown it in a single panel — a p99 pinned at the renew
        // deadline is the whole story — and the others make flapping alertable.
        let leader_is_leader = m
            .i64_gauge("kopiur_leader_is_leader")
            .with_description(
                "1 if this replica holds the leader Lease, 0 otherwise. Resource gauges are \
                 reported only by the leader.",
            )
            .build();
        let leader_transitions = m
            .u64_counter("kopiur_leader_transitions")
            .with_description(
                "Times this replica became leader. Normally once per process start; a \
                 climbing rate means leadership is flapping.",
            )
            .build();
        let leader_renew_failures = m
            .u64_counter("kopiur_leader_renew_failures")
            .with_description(
                "Failed leader Lease renew attempts, by reason (stalled|transport|conflict). \
                 They are retried and do not by themselves lose leadership; a sustained rate \
                 is an early warning.",
            )
            .build();
        let leader_renew_duration = m
            .f64_histogram("kopiur_leader_renew_duration_seconds")
            .with_description(
                "Duration of one leader Lease renew attempt. Healthy is a few milliseconds; \
                 a p99 near the renew deadline means leadership is at risk.",
            )
            .with_boundaries(vec![0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0])
            .build();

        let backup_verified_timestamp = m
            .i64_gauge("kopiur_snapshot_verified_timestamp_seconds")
            .with_description(
                "Unix timestamp of the most recent successful SnapshotPolicy verification \
                 (quick or deep), from status.lastVerified.",
            )
            .build();
        let snapshots_completed = m
            .u64_counter("kopiur_snapshots_completed")
            .with_description(
                "Finished Snapshot runs, by result (succeeded|failed), namespace, and policy. \
                 Unlike kopiur_resource_phase, it survives the Snapshot's deletion.",
            )
            .build();
        let snapshot_deletion_failures = m
            .u64_counter("kopiur_snapshot_deletion_failures")
            .with_description("Total kopia snapshot-deletion failures during finalizer handling.")
            .build();
        let orphaned_snapshots = m
            .u64_counter("kopiur_orphaned_snapshots")
            .with_description(
                "Total snapshots orphaned (Orphan policy or skip-snapshot-cleanup annotation).",
            )
            .build();
        let snapshot_deletions = m
            .u64_counter("kopiur_snapshot_deletions")
            .with_description(
                "Snapshot finalizer outcomes, by outcome (deleted|retained|orphaned| \
                 cascade_retained|policy_cascade_retained) and namespace. Failed kopia \
                 deletes are counted in kopiur_snapshot_deletion_failures_total instead.",
            )
            .build();
        let snapshots_cascade_retained = m
            .u64_counter("kopiur_snapshots_cascade_retained")
            .with_description(
                "Snapshots kept because their SnapshotSchedule was deleted or replaced with \
                 onScheduleDelete: Retain. Same count as \
                 kopiur_snapshot_deletions{outcome=\"cascade_retained\"}.",
            )
            .build();
        let snapshots_policy_cascade_retained = m
            .u64_counter("kopiur_snapshots_policy_cascade_retained")
            .with_description(
                "Snapshots kept because their SnapshotPolicy was deleted with \
                 onPolicyDelete: Retain. Same count as \
                 kopiur_snapshot_deletions{outcome=\"policy_cascade_retained\"}.",
            )
            .build();
        let policy_cascade_children_deleted = m
            .u64_counter("kopiur_policy_cascade_children_deleted")
            .with_description(
                "Snapshot CRs deleted because their SnapshotPolicy was deleted, by mode \
                 (retain = kopia snapshot kept; delete = kopia snapshot deleted, subject to \
                 the mass-deletion breaker).",
            )
            .build();
        let replication_runs = m
            .u64_counter("kopiur_replication_runs")
            .with_description(
                "Finished replication runs, by kind (RepositoryReplication|SnapshotReplication), \
                 trigger (cron|manual) and outcome (succeeded|failed). Counted once per run.",
            )
            .build();
        let snapshot_delete_batch_jobs = m
            .u64_counter("kopiur_snapshot_delete_batch_jobs")
            .with_description("Batch-delete mover Jobs, by outcome (succeeded|failed).")
            .build();
        let snapshot_delete_batch_members = m
            .u64_counter("kopiur_snapshot_delete_batch_members")
            .with_description(
                "Snapshots handled by a batch-delete Job, by outcome (deleted|failed). Each \
                 Snapshot is counted on its own.",
            )
            .build();
        let work_spec_cms_swept = m
            .u64_counter("kopiur_work_spec_cms_swept")
            .with_description("Orphaned mover work-spec ConfigMaps deleted by the periodic sweep.")
            .build();
        let projected_secrets_swept = m
            .u64_counter("kopiur_projected_secrets_swept")
            .with_description(
                "Legacy per-run projected credential Secrets deleted by the periodic sweep.",
            )
            .build();
        let creds_secrets_reaped = m
            .u64_counter("kopiur_creds_secrets_reaped")
            .with_description(
                "Projected credential Secrets deleted once no mover Job needs them, by `by` \
                 (terminal = the owning CR's reconciler, sweep = the periodic sweep). A steady \
                 `by=sweep` rate means the reconciler cleanup is not working.",
            )
            .build();
        let restore_repository_retries = m
            .u64_counter("kopiur_restore_repository_retries")
            .with_description(
                "Restore attempts that failed because the repository was unreachable and \
                 were scheduled to run again.",
            )
            .build();
        let projected_secrets_live = m
            .i64_gauge("kopiur_projected_secrets_live")
            .with_description(
                "Projected credential Secrets that currently exist, sampled each sweep. \
                 Alert on deriv() > 0 over a day (a leak).",
            )
            .build();
        let group_snapshots_live = m
            .i64_gauge("kopiur_volume_group_snapshots_live")
            .with_description(
                "Shared CSI VolumeGroupSnapshots that currently exist, sampled each sweep. \
                 Alert on deriv() > 0 over a day (a leak).",
            )
            .build();
        let snapshots_adopted = m
            .u64_counter("kopiur_snapshots_adopted")
            .with_description(
                "Discovered Snapshots adopted by a matching SnapshotPolicy, by namespace and \
                 policy. Adopted Snapshots are pruned by the policy's retention.",
            )
            .build();
        let schedule_backups_created = m
            .u64_counter("kopiur_schedule_snapshots_created")
            .with_description("Total Snapshot CRs created by a SnapshotSchedule.")
            .build();
        let secrets_projected = m
            .u64_counter("kopiur_secrets_projected")
            .with_description(
                "Credential Secrets copied into a mover Job's namespace \
                 (spec.credentialProjection).",
            )
            .build();
        let backups_refused = m
            .u64_counter("kopiur_snapshot_refusals")
            .with_description(
                "Backups refused by policy (e.g. a ReadOnly repository), by reason. Not \
                 counted as reconcile errors.",
            )
            .build();
        let health_probe_failures = m
            .u64_counter("kopiur_repository_health_probe_failures")
            .with_description(
                "Backend health-probe alerts, by kind and outcome (vanished = backend reachable \
                 but repository missing; unreachable = backend, mount or auth failure; \
                 timed_out = probe Job hit its deadline).",
            )
            .build();
        let breaker_trips = m
            .u64_counter("kopiur_repository_breaker_trips")
            .with_description(
                "Times a repository went Degraded after exceeding \
                 spec.health.probe.failureThreshold, by kind, namespace, name, and probe_kind \
                 (vanished|unreachable|timed_out). Backups and replication pause until it \
                 recovers.",
            )
            .build();
        let repository_seeds = m
            .u64_counter("kopiur_repository_seed")
            .with_description(
                "spec.seed outcomes, by mode (blob = copy from a mirror backend; migrate = \
                 copy from another repository) and outcome (seeded|already_initialized|failed).",
            )
            .build();

        let repo_size_bytes = m
            .i64_gauge("kopiur_repo_size_bytes")
            .with_description(
                "Logical bytes under management (sum of the latest snapshot per source).",
            )
            .build();
        let repo_snapshot_count = m
            .i64_gauge("kopiur_repo_snapshot_count")
            .with_description("Number of snapshots in the repository.")
            .build();
        let repo_discovered_backups = m
            .i64_gauge("kopiur_repo_discovered_snapshots")
            .with_description("Number of backups discovered in the repository catalog.")
            .build();
        let repo_foreign_snapshots = m
            .i64_gauge("kopiur_repo_foreign_snapshots")
            .with_description(
                "Snapshots in the repository that belong to another cluster \
                 (identityDefaults.cluster).",
            )
            .build();
        let repo_maintenance_configured = m
            .i64_gauge("kopiur_repository_maintenance_configured")
            .with_description(
                "1 if a Maintenance CR covers the repository, 0 otherwise. Without \
                 maintenance, storage is never reclaimed.",
            )
            .build();

        let restore_duration_seconds = m
            .i64_gauge("kopiur_restore_duration_seconds")
            .with_description("Wall-clock duration in seconds of the last restore Job.")
            .build();
        let maintenance_reclaimed_bytes = m
            .i64_gauge("kopiur_maintenance_last_reclaimed_bytes")
            .with_description("Bytes reclaimed by the last full maintenance run.")
            .build();

        Metrics {
            provider: Arc::new(provider),
            reconciliations,
            reconcile_errors,
            failure_events_dropped,
            reconcile_duration,
            kube_client_requests,
            watcher_restarts,
            backup_verified_timestamp,
            snapshots_completed,
            snapshot_deletion_failures,
            orphaned_snapshots,
            snapshot_deletions,
            snapshots_cascade_retained,
            snapshots_policy_cascade_retained,
            policy_cascade_children_deleted,
            snapshot_delete_batch_jobs,
            replication_runs,
            snapshot_delete_batch_members,
            work_spec_cms_swept,
            projected_secrets_swept,
            creds_secrets_reaped,
            restore_repository_retries,
            projected_secrets_live,
            group_snapshots_live,
            snapshots_adopted,
            schedule_backups_created,
            secrets_projected,
            backups_refused,
            health_probe_failures,
            breaker_trips,
            repository_seeds,
            repo_size_bytes,
            repo_snapshot_count,
            repo_discovered_backups,
            repo_foreign_snapshots,
            repo_maintenance_configured,
            restore_duration_seconds,
            leader_is_leader,
            leader_transitions,
            leader_renew_failures,
            leader_renew_duration,
            maintenance_reclaimed_bytes,
        }
    }

    // ---- reconcile loop ----------------------------------------------------

    /// Record a completed reconcile of `kind` lasting `seconds`.
    pub fn record_reconcile(&self, kind: &str, seconds: f64) {
        let attrs = [KeyValue::new("kind", kind.to_string())];
        self.reconciliations.add(1, &attrs);
        self.reconcile_duration.record(seconds, &attrs);
    }

    /// Record a reconcile error of `kind` with the given error `class`.
    pub fn record_error(&self, kind: &str, class: &str) {
        self.reconcile_errors.add(
            1,
            &[
                KeyValue::new("kind", kind.to_string()),
                KeyValue::new("class", class.to_string()),
            ],
        );
    }

    /// Count a reconcile-failure Warning Event that was dropped instead of
    /// published. `cause` ∈ {"transport", "saturated", "timeout"} — see the
    /// counter description; a burst is the /metrics-visible signature of an
    /// apiserver outage (when Events themselves cannot get through).
    pub fn record_failure_event_dropped(&self, cause: &'static str) {
        self.failure_events_dropped
            .add(1, &[KeyValue::new("cause", cause)]);
    }

    // ---- kube client + watch plumbing ---------------------------------------

    /// Build the tower [`crate::kube_metrics::KubeClientMetricsLayer`] that
    /// stamps `kopiur_kube_client_requests_total{..., client}` on every request
    /// of one kube client. `client` is a closed set at the call sites
    /// (`main`/`exec`/`election` in `startup::run`) — a `&'static str` so a new
    /// pool can't mint an unbounded label value at runtime.
    pub fn kube_client_layer(
        &self,
        client: &'static str,
    ) -> crate::kube_metrics::KubeClientMetricsLayer {
        crate::kube_metrics::KubeClientMetricsLayer::new(self.kube_client_requests.clone(), client)
    }

    /// Count one watch-stream error (→ backoff + watch restart) on a stream
    /// kopiur drives itself, labeled by the watched `kind`. `&str` (not
    /// `&'static`) because the referent streams derive the kind from
    /// `K::kind()` at runtime — still bounded: it is always a Kubernetes kind
    /// name, never free text.
    pub fn inc_watcher_restart(&self, kind: &str) {
        self.watcher_restarts
            .add(1, &[KeyValue::new("kind", kind.to_string())]);
    }

    // ---- store-backed observable gauges ------------------------------------

    /// Register the observable gauges whose callbacks enumerate the controllers'
    /// reflector `Store`s at collection time. Call ONCE from `spawn_all` after the
    /// store handles exist (before the controllers are joined).
    ///
    /// Why observable (not sync): a sync gauge series can only be overwritten, never
    /// dropped, so a deleted or GC'd CR's `kopiur_resource_phase{...}==1` /
    /// `kopiur_snapshot_*` series would linger forever and keep firing staleness
    /// alerts (#172/#175). An observable gauge is re-derived from live store state
    /// each cycle, and the callback is the sole source of truth for that cycle: an
    /// attribute set it doesn't emit is simply absent from the collected point set,
    /// so a series disappears from the next Prometheus exposition — a series exists
    /// **iff** its CR exists.
    ///
    /// `kopiur_resource_phase` emits `1` for the **active** phase only — never a
    /// 0-valued series for the inactive phases (the old enumerate-and-reset flooded
    /// `/metrics` with `phase="…"}=0` lines). The active phase is `status.phase`, or
    /// the phase enum's `Default` when status is absent, so a just-created CR is
    /// visible (`Pending`/`Initializing`) rather than missing.
    ///
    /// The `policy` label (Snapshot series only) is **omitted** for snapshots with no
    /// `spec.policyRef` (discovered snapshots): the Prometheus exporter renders a
    /// missing attribute as no label at all, which is cleaner than `policy=""` and
    /// keeps discovered snapshots out of PromQL `by (policy)` groupings.
    pub fn register_resource_observers(&self, stores: ResourceStores) {
        let m = self.provider.meter();

        // Catalog coverage per repository (#476): 1 on the state matching
        // `status.catalog.coverage` as of the last scan. Store-backed like the
        // phase gauge — the series exists iff the CR does, so a `state="partial"`
        // alert resolves when its repository is deleted — and only the ACTIVE
        // state is emitted. Never scanned, or a state this build does not know
        // (`Unknown`, a newer operator's write), emits nothing rather than
        // minting an unbounded label.
        {
            let repositories = stores.repositories.clone();
            let cluster_repositories = stores.cluster_repositories.clone();
            let _ = m
                .i64_observable_gauge("kopiur_repo_catalog_coverage")
                .with_description(
                    "Catalog coverage from the last scan (1 on the current state: complete, \
                     capped, or partial). partial means deleted kopia snapshots are not \
                     removed from discovered Snapshots.",
                )
                .with_callback(move |o| {
                    let repos = repositories.state().into_iter().map(|r| {
                        (
                            r.namespace().unwrap_or_default(),
                            r.name_any(),
                            catalog_coverage(r.status.as_ref().and_then(|s| s.catalog.as_ref())),
                        )
                    });
                    let crepos = cluster_repositories.state().into_iter().map(|r| {
                        (
                            String::new(),
                            r.name_any(),
                            catalog_coverage(r.status.as_ref().and_then(|s| s.catalog.as_ref())),
                        )
                    });
                    for (ns, name, state) in repos.chain(crepos) {
                        if let Some(state) = state {
                            o.observe(
                                1,
                                &[
                                    KeyValue::new("namespace", ns),
                                    KeyValue::new("name", name),
                                    KeyValue::new("state", state),
                                ],
                            );
                        }
                    }
                })
                .build();
        }

        // Per-resource lifecycle phase across all four store-backed kinds. One series
        // per CR, valued 1 at its active phase.
        {
            let snapshots = stores.snapshots.clone();
            let repositories = stores.repositories.clone();
            let cluster_repositories = stores.cluster_repositories.clone();
            let restores = stores.restores.clone();
            let _ = m
                .i64_observable_gauge("kopiur_resource_phase")
                .with_description(
                    "1 for a resource's current phase, by kind, namespace, name, phase (and policy \
                     for Snapshots). Only the current phase is reported, never a 0.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        let phase = s
                            .status
                            .as_ref()
                            .and_then(|st| st.phase.clone())
                            .unwrap_or_default();
                        let mut attrs = vec![
                            KeyValue::new("kind", "Snapshot"),
                            KeyValue::new("namespace", s.namespace().unwrap_or_default()),
                            KeyValue::new("name", s.name_any()),
                            KeyValue::new("phase", phase.label().to_string()),
                        ];
                        if let Some(pr) = s.spec.policy_ref.as_ref() {
                            attrs.push(KeyValue::new("policy", pr.name.clone()));
                        }
                        o.observe(1, &attrs);
                    }
                    for r in repositories.state() {
                        let phase = r
                            .status
                            .as_ref()
                            .and_then(|st| st.phase.clone())
                            .unwrap_or_default();
                        o.observe(
                            1,
                            &phase_attrs(
                                "Repository",
                                &r.namespace().unwrap_or_default(),
                                &r.name_any(),
                                phase.label(),
                            ),
                        );
                    }
                    for r in cluster_repositories.state() {
                        let phase = r
                            .status
                            .as_ref()
                            .and_then(|st| st.phase.clone())
                            .unwrap_or_default();
                        // Cluster-scoped: empty namespace, matching the sync convention.
                        o.observe(
                            1,
                            &phase_attrs("ClusterRepository", "", &r.name_any(), phase.label()),
                        );
                    }
                    for r in restores.state() {
                        let phase = r
                            .status
                            .as_ref()
                            .and_then(|st| st.phase.clone())
                            .unwrap_or_default();
                        o.observe(
                            1,
                            &phase_attrs(
                                "Restore",
                                &r.namespace().unwrap_or_default(),
                                &r.name_any(),
                                phase.label(),
                            ),
                        );
                    }
                })
                .build();
        }

        // Per-Snapshot logical size in bytes, only when recorded.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_size_bytes")
                .with_description(
                    "Logical size in bytes of a Snapshot, from status.stats.sizeBytes.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if let Some(size) = s
                            .status
                            .as_ref()
                            .and_then(|st| st.stats.as_ref())
                            .and_then(|st| st.size_bytes)
                        {
                            o.observe(size, &snapshot_stat_attrs(&s));
                        }
                    }
                })
                .build();
        }

        // Per-Snapshot file count, only when known (unknown != 0).
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_files")
                .with_description(
                    "File count of a Snapshot (new+modified+unchanged). Absent when unknown.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if let Some(files) = s
                            .status
                            .as_ref()
                            .and_then(|st| st.stats.as_ref())
                            .and_then(snapshot_file_count)
                        {
                            o.observe(files, &snapshot_stat_attrs(&s));
                        }
                    }
                })
                .build();
        }

        // Per-Snapshot duration in seconds, only when recorded.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_duration_seconds")
                .with_description(
                    "Duration in seconds of a Snapshot, from status.timing.durationSeconds.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if let Some(dur) = s
                            .status
                            .as_ref()
                            .and_then(|st| st.timing.as_ref())
                            .and_then(|t| t.duration_seconds)
                        {
                            o.observe(dur, &snapshot_stat_attrs(&s));
                        }
                    }
                })
                .build();
        }

        // Per-Snapshot last-success timestamp: the MOVER-recorded status.timing.endTime
        // (a semantic change from the old Utc::now()-at-reconcile stamp), emitted only
        // for a Succeeded Snapshot. Feeds the Helm staleness alert.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_last_success_timestamp_seconds")
                .with_description(
                    "Unix timestamp of a Succeeded Snapshot, from status.timing.endTime.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if let Some(ts) = snapshot_success_unix(&s) {
                            o.observe(ts, &snapshot_stat_attrs(&s));
                        }
                    }
                })
                .build();
        }

        // Per-policy "latest successful backup" family: answers "latest per policy",
        // which the per-CR series cannot in PromQL (`max by` returns the max value,
        // not the newest run — issue #172). Each metric reflects the Succeeded
        // Snapshot with the greatest endTime per (namespace, policy).
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_policy_last_backup_success_timestamp_seconds")
                .with_description(
                    "endTime (unix seconds) of the latest Succeeded Snapshot per (namespace, policy).",
                )
                .with_callback(move |o| {
                    for p in latest_per_policy(&snapshots.state()) {
                        o.observe(p.end_unix, &policy_attrs(&p));
                    }
                })
                .build();
        }
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_policy_last_backup_duration_seconds")
                .with_description(
                    "Duration in seconds of the latest Succeeded Snapshot per (namespace, policy).",
                )
                .with_callback(move |o| {
                    for p in latest_per_policy(&snapshots.state()) {
                        if let Some(v) = p.duration_seconds {
                            o.observe(v, &policy_attrs(&p));
                        }
                    }
                })
                .build();
        }
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_policy_last_backup_size_bytes")
                .with_description(
                    "Logical size in bytes of the latest Succeeded Snapshot per (namespace, policy).",
                )
                .with_callback(move |o| {
                    for p in latest_per_policy(&snapshots.state()) {
                        if let Some(v) = p.size_bytes {
                            o.observe(v, &policy_attrs(&p));
                        }
                    }
                })
                .build();
        }
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_policy_last_backup_files")
                .with_description(
                    "File count of the latest Succeeded Snapshot per (namespace, policy), only \
                     when the count is known.",
                )
                .with_callback(move |o| {
                    for p in latest_per_policy(&snapshots.state()) {
                        if let Some(v) = p.files {
                            o.observe(v, &policy_attrs(&p));
                        }
                    }
                })
                .build();
        }
        // Per-policy backup HEALTH (issue #196): 1 when a policy's latest terminal
        // backup succeeded, 0 when it failed. `count(... == 1)` answers "how many of
        // my N policies are currently healthy" — a per-policy STATE the durable
        // `kopiur_snapshots_completed_total` run-counter cannot, since summing it over
        // a window counts every run (23 policies × N runs), not the 23 the user
        // expects for a healthy fleet. Store-backed, so a deleted policy's series
        // disappears on the next collection with no explicit cleanup.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshotpolicy_last_backup_success")
                .with_description(
                    "1 if a policy's latest finished backup succeeded, 0 if it failed, per \
                     (namespace, policy). Absent until a backup finishes.",
                )
                .with_callback(move |o| {
                    for h in policy_backup_health(&snapshots.state()) {
                        let mut attrs = vec![
                            KeyValue::new("namespace", h.namespace.clone()),
                            KeyValue::new("policy", h.policy.clone()),
                        ];
                        // Per-repo health for multi-repo fan-out rows (#368,
                        // audit M3); legacy rows keep the exact two-label set.
                        if let Some(repo) = &h.repository {
                            attrs.push(KeyValue::new("repository", repo.clone()));
                        }
                        o.observe(i64::from(h.healthy), &attrs);
                    }
                })
                .build();
        }
        // Mass-deletion breaker observability (M3 plumbing; M4 wires the
        // enforcement itself). Deliberately cheap and store-only: counts any
        // deleting Snapshot that still carries the cleanup finalizer, grouped
        // by its `status.resolved.repository` pin (unpinned → the single
        // "unknown"/"unknown" bucket, never a per-repo guess). This is
        // COARSER than the breaker's own count — it does not exclude operator
        // prunes and never re-runs `plan_deletion` (which needs the
        // SnapshotSchedule store this callback doesn't have) — so it may read
        // higher than the threshold-relevant count. These are observability
        // gauges, not the enforcement path.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_deletions_pending_external")
                .with_description(
                    "Snapshots being deleted that still carry the cleanup finalizer, by \
                     repo_kind and repo_name (\"unknown\" if unresolved). Includes operator \
                     prunes, so it can read higher than the mass-deletion breaker's count.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if !counts_toward_deletion_gauge(&s) {
                            continue;
                        }
                        o.observe(1, &repo_gauge_attrs(crate::snapshot::pinned_repository(&s)));
                    }
                })
                .build();
        }
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_deletions_held")
                .with_description(
                    "Snapshots held by the mass-deletion breaker (DeletionHeld=True), by \
                     repo_kind and repo_name (\"unknown\" if unresolved).",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if !counts_toward_deletion_gauge(&s) || !deletion_held(&s) {
                            continue;
                        }
                        o.observe(1, &repo_gauge_attrs(crate::snapshot::pinned_repository(&s)));
                    }
                })
                .build();
        }
        // Per-policy consecutive-failure streak + live-CR count (M6, #345). These
        // were sync gauges written from the SnapshotPolicy reconcile, which left a
        // deleted policy's series behind forever (the #172/#175 defect class) and
        // froze the streak whenever the reconcile stopped running. Store-backed,
        // they are re-derived from the Snapshot store each collection: a series
        // exists iff the policy currently has >= 1 Snapshot CR carrying its
        // `spec.policyRef` (the same policy attribution as `kopiur_resource_phase`),
        // and it vanishes with the last CR. Labels stay {namespace, name} with
        // `name` = the SnapshotPolicy name, for series continuity with the old
        // sync gauges.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_consecutive_failures")
                .with_description(
                    "Failed backups since the latest Succeeded one, per SnapshotPolicy \
                     (namespace, name). Absent while the policy has no Snapshot CRs.",
                )
                .with_callback(move |o| {
                    for p in policy_snapshot_counts(&snapshots.state()) {
                        o.observe(p.consecutive_failures, &policy_population_attrs(&p));
                    }
                })
                .build();
        }
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshots_live")
                .with_description(
                    "Snapshot CRs per SnapshotPolicy (namespace, name). A policy without \
                     `spec.retention` never prunes, so this keeps growing.",
                )
                .with_callback(move |o| {
                    for p in policy_snapshot_counts(&snapshots.state()) {
                        o.observe(p.live, &policy_population_attrs(&p));
                    }
                })
                .build();
        }
        // Snapshots parked behind a not-Ready repository (M6, #345): the circuit
        // breaker holds them Pending (Ready reason `RepositoryNotReady`) rather
        // than refusing them, so this is the "deferred work" population that
        // drains automatically once the repository recovers.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_gated")
                .with_description(
                    "Pending Snapshots waiting for their repository to become Ready \
                     (RepositoryNotReady), per namespace and policy.",
                )
                .with_callback(move |o| {
                    for g in gated_snapshot_counts(&snapshots.state()) {
                        let mut attrs = vec![KeyValue::new("namespace", g.namespace.clone())];
                        if let Some(policy) = g.policy.as_ref() {
                            attrs.push(KeyValue::new("policy", policy.clone()));
                        }
                        o.observe(g.count, &attrs);
                    }
                })
                .build();
        }
        // Snapshots parked behind a FULL repository mover-Job pool
        // (`spec.concurrency.maxConcurrentJobs` / KOPIUR_MAX_CONCURRENT_JOBS):
        // `RepositorySlotAvailable=False`. Sibling of `kopiur_snapshot_gated`,
        // and deliberately a SEPARATE series: a not-Ready repository is a fault
        // to investigate, a full pool is the cap doing its job. Conflating them
        // would make a correctly-throttled fleet indistinguishable from a broken
        // one on the same alert.
        //
        // Observable, so the series vanishes the moment the run is admitted or
        // deleted — a sync gauge could only zero it, and a lingering
        // `waiting_for_slot == 0` line per Snapshot ever queued is exactly the
        // #172/#175 staleness this family was rewritten to avoid.
        {
            let snapshots = stores.snapshots.clone();
            let _ = m
                .i64_observable_gauge("kopiur_snapshot_waiting_for_slot")
                .with_description(
                    "1 for each Snapshot waiting for a mover slot on its repository \
                     (RepositorySlotAvailable=False), by repository_kind, repository, \
                     namespace and name. `sum by (repository)` is the queue depth.",
                )
                .with_callback(move |o| {
                    for s in snapshots.state() {
                        if waiting_for_slot(&s) {
                            o.observe(1, &waiting_for_slot_attrs(&s));
                        }
                    }
                })
                .build();
        }
        // Repository circuit-breaker observability (M6, #345), over BOTH
        // repository stores. `kind`/`namespace`/`name` labeling matches
        // `kopiur_resource_phase`: a ClusterRepository carries namespace="".
        //
        // The consecutive-failures gauge is emitted whenever `status.health`
        // exists (the probe has run at least once): a 0 after recovery is the
        // informative "streak cleared" signal, and the store-backed philosophy —
        // a series exists iff it is meaningful, and dies with the CR — is
        // preserved because absence of health status (probe disabled / never
        // ran) is genuinely "unknown", not a healthy 0.
        {
            let repositories = stores.repositories.clone();
            let cluster_repositories = stores.cluster_repositories.clone();
            let _ = m
                .i64_observable_gauge("kopiur_repository_consecutive_backend_failures")
                .with_description(
                    "Consecutive failed backend connects, from \
                     status.health.consecutiveProbeFailures, per repository (kind, namespace, \
                     name; namespace is empty for a ClusterRepository).",
                )
                .with_callback(move |o| {
                    for r in repositories.state() {
                        let Some(st) = r.status.as_ref() else {
                            continue;
                        };
                        if let Some(n) = repo_consecutive_backend_failures(st.health.as_ref()) {
                            o.observe(
                                n,
                                &repo_health_attrs(
                                    "Repository",
                                    &r.namespace().unwrap_or_default(),
                                    &r.name_any(),
                                ),
                            );
                        }
                    }
                    for r in cluster_repositories.state() {
                        let Some(st) = r.status.as_ref() else {
                            continue;
                        };
                        if let Some(n) = repo_consecutive_backend_failures(st.health.as_ref()) {
                            o.observe(
                                n,
                                &repo_health_attrs("ClusterRepository", "", &r.name_any()),
                            );
                        }
                    }
                })
                .build();
        }
        // Breaker-open marker: the series EXISTS only while the breaker is open
        // (phase Degraded + BackendReachable=False) and its value is the episode
        // start (status.health.firstFailureAt), so `time() - metric` is "how long
        // has this breaker been open" and recovery removes the series entirely.
        {
            let repositories = stores.repositories.clone();
            let cluster_repositories = stores.cluster_repositories.clone();
            let _ = m
                .i64_observable_gauge("kopiur_repository_breaker_open_since_timestamp_seconds")
                .with_description(
                    "Unix timestamp of status.health.firstFailureAt while a repository is \
                     Degraded with BackendReachable=False, per repository (kind, namespace, \
                     name; namespace is empty for a ClusterRepository).",
                )
                .with_callback(move |o| {
                    for r in repositories.state() {
                        let Some(st) = r.status.as_ref() else {
                            continue;
                        };
                        if let Some(ts) = breaker_open_since(
                            st.phase.as_ref(),
                            st.health.as_ref(),
                            &st.conditions,
                        ) {
                            o.observe(
                                ts,
                                &repo_health_attrs(
                                    "Repository",
                                    &r.namespace().unwrap_or_default(),
                                    &r.name_any(),
                                ),
                            );
                        }
                    }
                    for r in cluster_repositories.state() {
                        let Some(st) = r.status.as_ref() else {
                            continue;
                        };
                        if let Some(ts) = breaker_open_since(
                            st.phase.as_ref(),
                            st.health.as_ref(),
                            &st.conditions,
                        ) {
                            o.observe(
                                ts,
                                &repo_health_attrs("ClusterRepository", "", &r.name_any()),
                            );
                        }
                    }
                })
                .build();
        }
        // Breaker-open state with the CAUSE (#413/#414): value 1 for the same
        // open window as the timestamp gauge above, plus a `reason` label
        // (unreachable/vanished/timed_out) so alert rules can split a hard
        // outage — backups, replication AND maintenance paused — from the
        // self-healing slow-connect spiral, where maintenance keeps running
        // and the deadline escalates automatically.
        {
            let repositories = stores.repositories.clone();
            let cluster_repositories = stores.cluster_repositories.clone();
            let _ = m
                .i64_observable_gauge("kopiur_repository_breaker_open")
                .with_description(
                    "1 while a repository is Degraded with BackendReachable=False, per repository \
                     (kind, namespace, name) and reason (unreachable|vanished|timed_out). \
                     Backups and replication pause; maintenance still runs for timed_out.",
                )
                .with_callback(move |o| {
                    for r in repositories.state() {
                        let Some(st) = r.status.as_ref() else {
                            continue;
                        };
                        if let Some(reason) = breaker_open_reason(st.phase.as_ref(), &st.conditions)
                        {
                            let [kind, ns, name] = repo_health_attrs(
                                "Repository",
                                &r.namespace().unwrap_or_default(),
                                &r.name_any(),
                            );
                            o.observe(1, &[kind, ns, name, KeyValue::new("reason", reason)]);
                        }
                    }
                    for r in cluster_repositories.state() {
                        let Some(st) = r.status.as_ref() else {
                            continue;
                        };
                        if let Some(reason) = breaker_open_reason(st.phase.as_ref(), &st.conditions)
                        {
                            let [kind, ns, name] =
                                repo_health_attrs("ClusterRepository", "", &r.name_any());
                            o.observe(1, &[kind, ns, name, KeyValue::new("reason", reason)]);
                        }
                    }
                })
                .build();
        }
    }

    // ---- backup business metrics -------------------------------------------

    /// Count a Snapshot reaching a terminal phase. `result` is `succeeded` or
    /// `failed`; `policy` is omitted for a Snapshot without a `policyRef`. Call this
    /// exactly once per terminal transition — at the controller's finalize paths, NOT
    /// on every reconcile of an already-terminal Snapshot (reconciles re-run). Unlike
    /// the observable phase gauge, this counter is durable: it answers a
    /// time-windowed "how many backups completed" (issue #175).
    pub fn inc_snapshot_completed(&self, result: &'static str, ns: &str, policy: Option<&str>) {
        let mut attrs = vec![
            KeyValue::new("result", result),
            KeyValue::new("namespace", ns.to_string()),
        ];
        if let Some(policy) = policy {
            attrs.push(KeyValue::new("policy", policy.to_string()));
        }
        self.snapshots_completed.add(1, &attrs);
    }

    /// Stamp the Unix timestamp of a SnapshotPolicy's most recent successful
    /// verification (from `status.lastVerified`) for staleness alerting (ADR-0005 §4):
    /// `time() - kopiur_snapshot_verified_timestamp_seconds` is the verify age.
    pub fn set_snapshot_verified(&self, ns: &str, name: &str, ts: i64) {
        self.backup_verified_timestamp
            .record(ts, &ns_name(ns, name));
    }

    /// Count `n` credential Secrets projected into mover namespace `ns` (opt-in
    /// `spec.credentialProjection`).
    pub fn inc_secrets_projected(&self, ns: &str, n: u64) {
        self.secrets_projected
            .add(n, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count a snapshot-deletion (finalizer) failure in `namespace`.
    pub fn inc_snapshot_deletion_failure(&self, ns: &str) {
        self.snapshot_deletion_failures
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count a snapshot orphaned (Orphan policy / escape hatch) in `namespace`.
    pub fn inc_orphaned_snapshot(&self, ns: &str) {
        self.orphaned_snapshots
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count a `Snapshot` finalizer resolution in `namespace` with the given
    /// [`SnapshotDeletionOutcome`]. For [`SnapshotDeletionOutcome::CascadeRetained`],
    /// prefer [`Self::inc_snapshot_cascade_retained`], which calls this AND bumps
    /// the narrower cascade counter in one place.
    pub fn inc_snapshot_deletion(&self, ns: &str, outcome: SnapshotDeletionOutcome) {
        self.snapshot_deletions.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("outcome", outcome.as_str()),
            ],
        );
    }

    /// Record a `Snapshot` retained by the schedule-deletion cascade guard:
    /// bumps BOTH `kopiur_snapshot_deletions{outcome="cascade_retained"}` and
    /// the narrower `kopiur_snapshots_cascade_retained`, in the one place, so
    /// the two series can never drift apart. Call this INSTEAD OF
    /// `inc_snapshot_deletion(ns, SnapshotDeletionOutcome::CascadeRetained)`.
    pub fn inc_snapshot_cascade_retained(&self, ns: &str) {
        self.inc_snapshot_deletion(ns, SnapshotDeletionOutcome::CascadeRetained);
        self.snapshots_cascade_retained
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Record a `Snapshot` retained by the policy-deletion cascade: bumps BOTH
    /// `kopiur_snapshot_deletions{outcome="policy_cascade_retained"}` and the
    /// narrower `kopiur_snapshots_policy_cascade_retained`, in the one place,
    /// so the two series can never drift apart. Call this INSTEAD OF
    /// `inc_snapshot_deletion(ns, SnapshotDeletionOutcome::PolicyCascadeRetained)`.
    pub fn inc_snapshot_policy_cascade_retained(&self, ns: &str) {
        self.inc_snapshot_deletion(ns, SnapshotDeletionOutcome::PolicyCascadeRetained);
        self.snapshots_policy_cascade_retained
            .add(1, &[KeyValue::new("namespace", ns.to_string())]);
    }

    /// Count one `Snapshot` child acted on by the `SnapshotPolicy`
    /// deletion-cascade finalizer in `namespace`, under `mode`
    /// (`stamp_and_delete` under Retain, bare `delete_only` under Delete —
    /// NOT the non-blocking `stamp_only` reclassification).
    pub fn inc_policy_cascade_children_deleted(&self, ns: &str, mode: PolicyCascadeMode) {
        self.policy_cascade_children_deleted.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("mode", mode.as_str()),
            ],
        );
    }

    /// Count one replication run reaching a terminal mover-Job outcome.
    ///
    /// Called from exactly one place —
    /// [`crate::replication_run::observe_and_count_runs`], immediately after
    /// the durable `run-counted` marker lands on the Job — so cron and manual
    /// runs of both kinds are attributed by one rule and cannot double-count.
    pub fn inc_replication_run(
        &self,
        kind: ReplicationKind,
        trigger: ReplicationRunTrigger,
        outcome: ReplicationRunOutcome,
    ) {
        self.replication_runs.add(
            1,
            &[
                KeyValue::new("kind", kind.as_str()),
                KeyValue::new("trigger", trigger.as_str()),
                KeyValue::new("outcome", outcome.as_str()),
            ],
        );
    }

    /// Count one mass-deletion batch-delete Job reaching a terminal outcome.
    pub fn inc_snapshot_delete_batch_job(&self, outcome: BatchJobOutcome) {
        self.snapshot_delete_batch_jobs
            .add(1, &[KeyValue::new("outcome", outcome.as_str())]);
    }

    /// Count `n` batch-delete Job members resolving to `outcome`.
    pub fn inc_snapshot_delete_batch_members(&self, outcome: BatchMemberOutcome, n: u64) {
        self.snapshot_delete_batch_members
            .add(n, &[KeyValue::new("outcome", outcome.as_str())]);
    }

    /// Count `n` orphaned work-spec ConfigMaps deleted by one sweep pass.
    pub fn inc_work_spec_cms_swept(&self, n: u64) {
        self.work_spec_cms_swept.add(n, &[]);
    }

    /// Count `n` legacy per-run projected credential Secrets deleted by one
    /// sweep pass.
    pub fn inc_projected_secrets_swept(&self, n: u64) {
        self.projected_secrets_swept.add(n, &[]);
    }

    /// Count a restore attempt that failed because the repository was
    /// unreachable and will be retried (#813). A steadily rising rate while the
    /// repository reads `Ready` means the mover cannot reach a backend the
    /// controller can.
    pub fn inc_restore_repository_retries(&self, namespace: &str) {
        self.restore_repository_retries.add(
            1,
            &[opentelemetry::KeyValue::new(
                "namespace",
                namespace.to_string(),
            )],
        );
    }

    /// Count `n` projected credential Secrets reaped once no mover Job could still
    /// load them. `by` is the mechanism — `terminal` (the consuming CR's reconciler)
    /// or `sweep` (the periodic backstop) — and the two are deliberately NOT summed:
    /// in steady state the reconciler should get there first, so a persistent
    /// `by=sweep` rate is the signal that its reap has stopped firing.
    pub fn inc_creds_secrets_reaped(&self, by: &'static str, n: u64) {
        self.creds_secrets_reaped
            .add(n, &[opentelemetry::KeyValue::new("by", by)]);
    }

    /// Record the projected credential Secrets alive after a sweep pass.
    pub fn set_projected_secrets_live(&self, n: i64) {
        self.projected_secrets_live.record(n, &[]);
    }

    /// Record the shared `VolumeGroupSnapshot`s alive after a sweep pass.
    pub fn set_group_snapshots_live(&self, n: i64) {
        self.group_snapshots_live.record(n, &[]);
    }

    /// Count a Snapshot CR created by a SnapshotSchedule.
    pub fn inc_schedule_backup_created(&self, ns: &str, name: &str) {
        self.schedule_backups_created.add(1, &ns_name(ns, name));
    }

    /// Count `n` discovered Snapshots auto-adopted into a `SnapshotPolicy`
    /// (labels: `namespace`, `policy`). Called once per adoption wave with the
    /// wave's count.
    pub fn inc_snapshots_adopted(&self, ns: &str, policy: &str, n: u64) {
        self.snapshots_adopted.add(
            n,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("policy", policy.to_string()),
            ],
        );
    }

    /// Count a backup refused by policy. `reason` is the same machine-readable
    /// label as the Event/condition reason (e.g. `RepositoryReadOnly`,
    /// `PrivilegedMoverNotPermitted`) so dashboards and `kubectl get events`
    /// agree on the cause.
    pub fn inc_backup_refused(&self, ns: &str, name: &str, reason: &'static str) {
        self.backups_refused.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("name", name.to_string()),
                KeyValue::new("reason", reason),
            ],
        );
    }

    /// Count a backend health-probe alert (raised only after the debounce). `kind`
    /// is the repository kind (`Repository`/`ClusterRepository`); `outcome` is
    /// `vanished` or `unreachable`. Mirrors the `BackendReachable` condition reason.
    pub fn inc_health_probe_failure(&self, ns: &str, name: &str, kind: &str, outcome: &str) {
        self.health_probe_failures.add(
            1,
            &[
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("name", name.to_string()),
                KeyValue::new("kind", kind.to_string()),
                KeyValue::new("outcome", outcome.to_string()),
            ],
        );
    }

    /// Count a circuit-breaker opening (#345 M4): the repository transitioned to
    /// `Degraded` because the backend probe exceeded `failureThreshold` under
    /// `onFailure: Degrade`. Fired on the TRANSITION only (never on re-confirmed
    /// failures while already open). `kind` is `Repository`/`ClusterRepository`
    /// (`ns` empty for the latter); `probe_kind` is `vanished`/`unreachable`
    /// ([`crate::health::ProbeFailureKind::label`]), matching the
    /// health-probe-failure `outcome` label so the two counters join.
    pub fn inc_breaker_trip(&self, kind: &str, ns: &str, name: &str, probe_kind: &str) {
        self.breaker_trips.add(
            1,
            &[
                KeyValue::new("kind", kind.to_string()),
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("name", name.to_string()),
                KeyValue::new("probe_kind", probe_kind.to_string()),
            ],
        );
    }

    /// Count one `spec.seed` outcome on a repository bootstrap (#380). `kind` is
    /// `Repository`/`ClusterRepository` (`ns` empty for the latter); `mode` and
    /// `outcome` are closed sets — [`kopiur_api::seed::SeedMode::as_str`] and
    /// [`SeedOutcomeLabel::as_str`] — so neither label can grow an unbounded
    /// cardinality from a free string.
    pub fn inc_repository_seed(
        &self,
        kind: &str,
        ns: &str,
        name: &str,
        mode: kopiur_api::seed::SeedMode,
        outcome: SeedOutcomeLabel,
    ) {
        self.repository_seeds.add(
            1,
            &[
                KeyValue::new("kind", kind.to_string()),
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("name", name.to_string()),
                KeyValue::new("mode", mode.as_str()),
                KeyValue::new("outcome", outcome.as_str()),
            ],
        );
    }

    // ---- repository / restore / maintenance --------------------------------

    /// Set the repository size gauge.
    pub fn set_repo_size_bytes(&self, ns: &str, name: &str, bytes: i64) {
        self.repo_size_bytes.record(bytes, &ns_name(ns, name));
    }

    /// Set the repository snapshot-count, discovered-backup, and foreign-snapshot
    /// gauges (`foreign`: multi-cluster shared repo, `status.catalog.foreignSnapshotCount`).
    pub fn set_repo_catalog(
        &self,
        ns: &str,
        name: &str,
        snapshot_count: Option<i64>,
        discovered: Option<i64>,
        foreign: Option<i64>,
    ) {
        let labels = ns_name(ns, name);
        if let Some(v) = snapshot_count {
            self.repo_snapshot_count.record(v, &labels);
        }
        if let Some(v) = discovered {
            self.repo_discovered_backups.record(v, &labels);
        }
        if let Some(v) = foreign {
            self.repo_foreign_snapshots.record(v, &labels);
        }
    }

    /// Set the maintenance-configured gauge for a repository: 1 if a `Maintenance`
    /// CR references it, 0 otherwise. `kind` is `Repository`/`ClusterRepository`;
    /// `ns` is empty for a cluster-scoped `ClusterRepository`.
    pub fn set_repository_maintenance_configured(
        &self,
        kind: &str,
        ns: &str,
        name: &str,
        configured: bool,
    ) {
        self.repo_maintenance_configured.record(
            configured as i64,
            &[
                KeyValue::new("kind", kind.to_string()),
                KeyValue::new("namespace", ns.to_string()),
                KeyValue::new("name", name.to_string()),
            ],
        );
    }

    /// Set the last restore's duration gauge.
    pub fn set_restore_duration(&self, ns: &str, name: &str, seconds: i64) {
        self.restore_duration_seconds
            .record(seconds, &ns_name(ns, name));
    }

    /// Record whether this replica currently holds the election Lease, bumping
    /// the transition counter on each acquisition.
    pub fn set_leader(&self, leading: bool) {
        self.leader_is_leader.record(leading as i64, &[]);
        if leading {
            self.leader_transitions.add(1, &[]);
        }
    }

    /// Record one renew attempt: how long it took, and why it failed if it did.
    ///
    /// `reason` is `None` on success. Kept as a closed set of `&'static str`
    /// at the call sites rather than free-form text — this is a metric label,
    /// and unbounded cardinality here would be a footgun on a busy cluster.
    pub fn record_leader_renew(&self, seconds: f64, reason: Option<&'static str>) {
        self.leader_renew_duration.record(seconds, &[]);
        if let Some(reason) = reason {
            self.leader_renew_failures
                .add(1, &[KeyValue::new("reason", reason)]);
        }
    }

    /// Set the last full-maintenance reclaimed-bytes gauge.
    pub fn set_maintenance_reclaimed_bytes(&self, ns: &str, name: &str, bytes: i64) {
        self.maintenance_reclaimed_bytes
            .record(bytes, &ns_name(ns, name));
    }

    // ---- exposition --------------------------------------------------------

    /// Render the Prometheus text exposition for the `/metrics` endpoint.
    pub fn gather(&self) -> Vec<u8> {
        self.provider.gather()
    }
}

fn ns_name(ns: &str, name: &str) -> [KeyValue; 2] {
    [
        KeyValue::new("namespace", ns.to_string()),
        KeyValue::new("name", name.to_string()),
    ]
}

/// The reflector `Store` handles the observable-gauge callbacks read at collection
/// time. `Store<K>` is `Clone` (a shared cache handle); the callbacks clone the
/// ones they need.
pub struct ResourceStores {
    /// The `Snapshot` controller's reflector cache.
    pub snapshots: Store<Snapshot>,
    /// The `Repository` controller's reflector cache.
    pub repositories: Store<Repository>,
    /// The `ClusterRepository` controller's reflector cache.
    pub cluster_repositories: Store<ClusterRepository>,
    /// The `Restore` controller's reflector cache.
    pub restores: Store<Restore>,
}

/// Attributes for a `kopiur_resource_phase` series without a `policy` label
/// (Repository/ClusterRepository/Restore, and discovered Snapshots go through the
/// Snapshot-specific path).
fn phase_attrs(kind: &'static str, ns: &str, name: &str, phase: &str) -> [KeyValue; 4] {
    [
        KeyValue::new("kind", kind),
        KeyValue::new("namespace", ns.to_string()),
        KeyValue::new("name", name.to_string()),
        // Owned: a phase label is `&'static str` for every canonical variant but
        // borrows the CR's own string for `Unknown`, so it cannot be a `&'static`.
        KeyValue::new("phase", phase.to_string()),
    ]
}

/// Whether a `Snapshot` counts toward the deletion-observability gauges
/// (`kopiur_snapshot_deletions_pending_external`/`_held`): it is being deleted
/// and still carries the cleanup finalizer. Deliberately NOT the
/// mass-deletion breaker's own predicate, which additionally excludes
/// operator prunes and needs the owning `SnapshotSchedule` — see the gauges'
/// registration comment for why these diverge. Pure so the counting rule is
/// unit-tested off-OTel.
fn counts_toward_deletion_gauge(backup: &Snapshot) -> bool {
    backup.metadata.deletion_timestamp.is_some()
        && backup
            .metadata
            .finalizers
            .as_ref()
            .is_some_and(|f| f.iter().any(|x| x == SNAPSHOT_CLEANUP_FINALIZER))
}

/// Whether a `Snapshot`'s deletion is currently HELD by the mass-deletion
/// breaker (`DeletionHeld=True`). Pure so it's unit-tested off-OTel.
fn deletion_held(backup: &Snapshot) -> bool {
    backup.status.as_ref().is_some_and(|s| {
        s.conditions
            .iter()
            .any(|c| c.type_ == DELETION_HELD_CONDITION && c.status == "True")
    })
}

/// The lowercase `state` label for a repository's catalog coverage, or `None`
/// when there is nothing to emit: never scanned, or a value this build does not
/// recognize (an exhaustive match, so a new canonical state must be labeled here).
fn catalog_coverage(
    catalog: Option<&kopiur_api::repository::CatalogStatus>,
) -> Option<&'static str> {
    match catalog?.coverage.as_ref()? {
        CatalogCoverage::Complete => Some("complete"),
        CatalogCoverage::Capped => Some("capped"),
        CatalogCoverage::Partial => Some("partial"),
        CatalogCoverage::Unknown(_) => None,
    }
}

/// `repo_kind`/`repo_name` attributes for the deletion-observability gauges:
/// the pinned repository's kind/name, or the single conservative
/// "unknown"/"unknown" bucket when unpinned — never a per-repo guess, and
/// never every-repo double-counting. Pure so the label mapping is
/// unit-tested off-OTel.
fn repo_gauge_attrs(pinned: Option<&RepositoryRef>) -> [KeyValue; 2] {
    let (kind, name) = match pinned {
        Some(r) => (
            match r.kind {
                RepositoryKind::Repository => "Repository",
                RepositoryKind::ClusterRepository => "ClusterRepository",
            },
            r.name.clone(),
        ),
        None => ("unknown", "unknown".to_string()),
    };
    [
        KeyValue::new("repo_kind", kind),
        KeyValue::new("repo_name", name),
    ]
}

/// Attributes for a per-Snapshot stat series: `namespace`, `name`, and `policy`
/// only when the Snapshot has a `policyRef` (omitted for discovered snapshots).
fn snapshot_stat_attrs(s: &Snapshot) -> Vec<KeyValue> {
    let mut attrs = vec![
        KeyValue::new("namespace", s.namespace().unwrap_or_default()),
        KeyValue::new("name", s.name_any()),
    ];
    if let Some(pr) = s.spec.policy_ref.as_ref() {
        attrs.push(KeyValue::new("policy", pr.name.clone()));
    }
    attrs
}

/// Attributes for the store-backed per-policy population gauges
/// (`kopiur_snapshots_live` / `kopiur_snapshot_consecutive_failures`):
/// `namespace`/`name` for series continuity with the old sync gauges, plus
/// `repository` only for a repo-pinned (multi-repo) group.
fn policy_population_attrs(p: &PolicySnapshots) -> Vec<KeyValue> {
    let mut attrs = ns_name(&p.namespace, &p.policy).to_vec();
    if let Some(repo) = &p.repository {
        attrs.push(KeyValue::new("repository", repo.clone()));
    }
    attrs
}

/// The mint-time repository pin of a Snapshot, as the normalized repo key —
/// the per-repo metrics dimension (#368). `Some` ONLY when the row carries a
/// `spec.repository` pin, which only multi-repo fan-out children (and
/// replication copies, which have no `policyRef` and never reach the policy
/// families) do — so every legacy row yields `None` and its series keep their
/// exact pre-feature label sets.
fn snapshot_repo_pin(s: &Snapshot) -> Option<String> {
    s.spec
        .repository
        .as_ref()
        .map(|pin| kopiur_api::common::repo_key(pin, &s.namespace().unwrap_or_default()))
}

/// Attributes for a per-policy "latest" series: `namespace`, `policy`, and —
/// only for a repo-pinned (multi-repo) group — `repository`. A `Vec` rather
/// than the old fixed `[KeyValue; 2]` (audit M4) so the optional dimension
/// can exist at all; unpinned groups emit exactly the legacy two-label set.
fn policy_attrs(p: &PolicyLatest) -> Vec<KeyValue> {
    let mut attrs = vec![
        KeyValue::new("namespace", p.namespace.clone()),
        KeyValue::new("policy", p.policy.clone()),
    ];
    if let Some(repo) = &p.repository {
        attrs.push(KeyValue::new("repository", repo.clone()));
    }
    attrs
}

/// File count for a Snapshot's stats, preserving the "unknown != 0" rule: `Some`
/// only when at least one of new/modified/unchanged is recorded, so an unmeasured
/// count is an absent series rather than a bogus `0`. Pure — unit-tested off-OTel.
fn snapshot_file_count(stats: &SnapshotStats) -> Option<i64> {
    match (stats.files_new, stats.files_modified, stats.files_unchanged) {
        (None, None, None) => None,
        (a, b, c) => Some(a.unwrap_or(0) + b.unwrap_or(0) + c.unwrap_or(0)),
    }
}

/// Parse an RFC3339 timestamp to whole unix seconds; `None` on a parse failure.
fn parse_unix_seconds(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|t| t.timestamp())
}

/// The mover-recorded success timestamp of a Snapshot: `status.timing.endTime` as
/// unix seconds, but only when `phase == Succeeded`. `None` otherwise.
fn snapshot_success_unix(s: &Snapshot) -> Option<i64> {
    let status = s.status.as_ref()?;
    // `Unchanged` counts. It means the source WAS read and hashed and is
    // protected — by the previous snapshot rather than a new one. Gating on
    // `Succeeded` alone freezes this timestamp for any policy with
    // `ignoreIdenticalSnapshots` over static data, and `KopiurBackupStale`
    // then pages for the healthy case (#351).
    let counts_as_backup = status.phase.as_ref().is_some_and(|p| match p {
        SnapshotPhase::Succeeded | SnapshotPhase::Unchanged => true,
        SnapshotPhase::Pending
        | SnapshotPhase::Running
        | SnapshotPhase::Failed
        | SnapshotPhase::Deleting
        // A discovered row mirrors a snapshot the operator did not produce and
        // carries no run timing of its own.
        | SnapshotPhase::Discovered => false,
        // Never claim a fresh backup from a phase this build cannot interpret:
        // a wrongly-advanced liveness timestamp silences `KopiurBackupStale`.
        SnapshotPhase::Unknown(_) => false,
    });
    if !counts_as_backup {
        return None;
    }
    status
        .timing
        .as_ref()?
        .end_time
        .as_deref()
        .and_then(parse_unix_seconds)
}

/// The latest successful backup for one (namespace, policy[, repository])
/// group. `repository` is the mint-time spec pin ([`snapshot_repo_pin`]):
/// `Some` only for a multi-repo fan-out group, `None` for every legacy row —
/// which is what keeps single-repo series byte-identical while a multi-repo
/// policy reports the latest backup PER REPOSITORY (interleaved per-repo runs
/// would otherwise make one flat "latest" flap between repos, audit M3).
#[derive(Debug, Clone, PartialEq)]
struct PolicyLatest {
    namespace: String,
    policy: String,
    repository: Option<String>,
    /// `status.timing.endTime` (unix seconds) of the winning Snapshot.
    end_unix: i64,
    duration_seconds: Option<i64>,
    size_bytes: Option<i64>,
    files: Option<i64>,
}

/// Reduce a Snapshot set to, per (namespace, policy), the **Succeeded** Snapshot
/// with the greatest `status.timing.endTime`. Snapshots without a `policyRef`,
/// without a Succeeded phase, or without a parseable `endTime` never participate.
/// Pure so "latest per policy" (unanswerable in PromQL, issue #172) is unit-tested
/// off-cluster. Output is sorted by (namespace, policy) for deterministic tests.
fn latest_per_policy(snapshots: &[Arc<Snapshot>]) -> Vec<PolicyLatest> {
    use std::collections::HashMap;
    let mut best: HashMap<(String, String, Option<String>), PolicyLatest> = HashMap::new();
    for s in snapshots {
        let Some(policy) = s.spec.policy_ref.as_ref().map(|p| p.name.clone()) else {
            continue;
        };
        let Some(status) = s.status.as_ref() else {
            continue;
        };
        // Succeeded ONLY, unlike `snapshot_success_unix` above — and the
        // difference is deliberate. These gauges report the size, duration and
        // file count of a snapshot; an `Unchanged` run has none of those,
        // because it produced no manifest. Letting it win "latest" would blank
        // out the size/duration/file series for a policy whose data simply
        // stopped changing. The last snapshot that actually exists stays the
        // one described here; liveness is the other function's job.
        let describes_a_manifest = status.phase.as_ref().is_some_and(|p| match p {
            SnapshotPhase::Succeeded => true,
            SnapshotPhase::Unchanged
            | SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered => false,
            // An uninterpretable phase describes nothing; leave the last real
            // snapshot as the one these size/duration/file series report.
            SnapshotPhase::Unknown(_) => false,
        });
        if !describes_a_manifest {
            continue;
        }
        let Some(end_unix) = status
            .timing
            .as_ref()
            .and_then(|t| t.end_time.as_deref())
            .and_then(parse_unix_seconds)
        else {
            continue;
        };
        let namespace = s.namespace().unwrap_or_default();
        let repository = snapshot_repo_pin(s);
        let candidate = PolicyLatest {
            namespace: namespace.clone(),
            policy: policy.clone(),
            repository: repository.clone(),
            end_unix,
            duration_seconds: status.timing.as_ref().and_then(|t| t.duration_seconds),
            size_bytes: status.stats.as_ref().and_then(|st| st.size_bytes),
            files: status.stats.as_ref().and_then(snapshot_file_count),
        };
        best.entry((namespace, policy, repository))
            .and_modify(|cur| {
                if candidate.end_unix > cur.end_unix {
                    *cur = candidate.clone();
                }
            })
            .or_insert(candidate);
    }
    let mut out: Vec<PolicyLatest> = best.into_values().collect();
    out.sort_by(|a, b| {
        (a.namespace.as_str(), a.policy.as_str(), &a.repository).cmp(&(
            b.namespace.as_str(),
            b.policy.as_str(),
            &b.repository,
        ))
    });
    out
}

/// Whether a policy's most recent *completed* backup succeeded (issue #196).
#[derive(Debug, Clone, PartialEq)]
struct PolicyHealth {
    namespace: String,
    policy: String,
    /// The mint-time spec pin ([`snapshot_repo_pin`]): per-repo health for a
    /// multi-repo fan-out (audit M3 — interleaved per-repo results would
    /// otherwise flap one flat health bit, so a permanently-failing repo B
    /// among repo A successes could never alert). `None` for legacy rows.
    repository: Option<String>,
    /// `true` when the latest terminal (Succeeded/Failed) Snapshot for this policy
    /// is Succeeded.
    healthy: bool,
}

/// Reduce a Snapshot set to, per (namespace, policy), whether that policy's LATEST
/// terminal backup succeeded — the signal behind `kopiur_snapshotpolicy_last_backup_success`.
///
/// This answers "of my N policies, how many currently have a healthy last backup"
/// (issue #196) — the question the durable `kopiur_snapshots_completed_total`
/// counter can't, because summing it over a window counts every *run*, not the
/// per-policy *state* (23 policies × N runs ≫ 23). "Latest" is by
/// `metadata.creationTimestamp` (always present, monotonic with attempt order), so
/// a policy whose newest attempt FAILED reports `0` even though an older run
/// succeeded. Only terminal (`Succeeded`/`Failed`) Snapshots carrying a `policyRef`
/// participate — an in-flight `Running`/`Pending` run never flips the state, and
/// `Discovered` snapshots (no `policyRef`) are excluded. A policy with no terminal
/// backup yet is simply absent (genuinely "unknown", not healthy or failed). Pure so
/// the reduction is unit-tested off-cluster; output sorted for deterministic tests.
fn policy_backup_health(snapshots: &[Arc<Snapshot>]) -> Vec<PolicyHealth> {
    use std::collections::HashMap;
    // (ns, policy, repo pin) -> (creation_unix of the winning terminal
    // snapshot, healthy). The pin dimension keeps each repository's health
    // independent (audit M3); legacy unpinned rows all share the `None` group.
    let mut best: HashMap<(String, String, Option<String>), (i64, bool)> = HashMap::new();
    for s in snapshots {
        let Some(policy) = s.spec.policy_ref.as_ref().map(|p| p.name.clone()) else {
            continue;
        };
        let healthy = match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
            // `Unchanged` is a healthy terminal outcome. Skipping it (the old
            // `_ => continue`) would leave the LAST FAILED run as the winning
            // observation forever, pinning the policy unhealthy and making
            // `KopiurSnapshotFailed`'s recovery gate unable to ever clear.
            Some(SnapshotPhase::Succeeded | SnapshotPhase::Unchanged) => true,
            Some(SnapshotPhase::Failed) => false,
            // Non-terminal / Discovered / Deleting never define "last backup"
            // (spelled out rather than `_ =>` so a new phase must be classified
            // here before it can compile).
            Some(
                SnapshotPhase::Pending
                | SnapshotPhase::Running
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered,
            )
            | None => continue,
            // An uninterpretable phase is neither healthy nor failed — leave the
            // policy's last *known* terminal observation standing rather than
            // guessing, in either direction.
            Some(SnapshotPhase::Unknown(_)) => continue,
        };
        let created = s
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|t| t.0.as_second())
            .unwrap_or(0);
        let namespace = s.namespace().unwrap_or_default();
        best.entry((namespace, policy, snapshot_repo_pin(s)))
            .and_modify(|cur| {
                if created >= cur.0 {
                    *cur = (created, healthy);
                }
            })
            .or_insert((created, healthy));
    }
    let mut out: Vec<PolicyHealth> = best
        .into_iter()
        .map(
            |((namespace, policy, repository), (_, healthy))| PolicyHealth {
                namespace,
                policy,
                repository,
                healthy,
            },
        )
        .collect();
    out.sort_by(|a, b| {
        (a.namespace.as_str(), a.policy.as_str(), &a.repository).cmp(&(
            b.namespace.as_str(),
            b.policy.as_str(),
            &b.repository,
        ))
    });
    out
}

/// Per-(namespace, policy) Snapshot population figures for the store-backed
/// `kopiur_snapshots_live` / `kopiur_snapshot_consecutive_failures` gauges.
#[derive(Debug, Clone, PartialEq)]
struct PolicySnapshots {
    namespace: String,
    policy: String,
    /// The mint-time spec pin ([`snapshot_repo_pin`]): per-repo streaks for a
    /// multi-repo fan-out (audit M3 — with one flat group, repo A's
    /// interleaved successes RESET the streak repo B's failures were building,
    /// so a permanently-failing repo B never crossed the `>= 3` alert). `None`
    /// for legacy rows, whose flat group is unchanged.
    repository: Option<String>,
    /// Snapshot CRs currently carrying this policy's `spec.policyRef`.
    live: i64,
    /// Trailing Failed streak before the latest Succeeded terminal backup
    /// ([`crate::snapshot_policy::consecutive_failures`]).
    consecutive_failures: i64,
}

/// Group a Snapshot set per (namespace, policy) — the same `spec.policyRef`
/// attribution as `kopiur_resource_phase` (Snapshots without a `policyRef` never
/// participate) — and reduce each group to its live count + consecutive-failure
/// streak. Pure so the store-derivation is unit-tested off-OTel; output sorted
/// for deterministic tests.
fn policy_snapshot_counts(snapshots: &[Arc<Snapshot>]) -> Vec<PolicySnapshots> {
    use std::collections::HashMap;
    let mut groups: HashMap<(String, String, Option<String>), Vec<&Snapshot>> = HashMap::new();
    for s in snapshots {
        let Some(policy) = s.spec.policy_ref.as_ref().map(|p| p.name.clone()) else {
            continue;
        };
        groups
            .entry((
                s.namespace().unwrap_or_default(),
                policy,
                snapshot_repo_pin(s),
            ))
            .or_default()
            .push(s.as_ref());
    }
    let mut out: Vec<PolicySnapshots> = groups
        .into_iter()
        .map(|((namespace, policy, repository), group)| PolicySnapshots {
            namespace,
            policy,
            repository,
            live: group.len() as i64,
            consecutive_failures: crate::snapshot_policy::consecutive_failures(
                group.iter().copied(),
            ),
        })
        .collect();
    out.sort_by(|a, b| {
        (a.namespace.as_str(), a.policy.as_str(), &a.repository).cmp(&(
            b.namespace.as_str(),
            b.policy.as_str(),
            &b.repository,
        ))
    });
    out
}

/// Per-(namespace, policy) count of gated Snapshots for `kopiur_snapshot_gated`;
/// `policy` is `None` (label omitted) for Snapshots without a `policyRef`.
#[derive(Debug, Clone, PartialEq)]
struct GatedSnapshots {
    namespace: String,
    policy: Option<String>,
    count: i64,
}

/// Whether a `Snapshot` is currently parked behind a not-Ready repository:
/// phase `Pending` (or unset — a just-created CR defaults to `Pending`) AND the
/// `Ready` condition carries reason `RepositoryNotReady`. Pure so the gating
/// predicate is unit-tested off-OTel.
fn snapshot_gated(s: &Snapshot) -> bool {
    let parked = match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        // Unset defaults to `Pending` for a just-created CR.
        None | Some(SnapshotPhase::Pending) => true,
        Some(
            SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged,
        ) => false,
        // A phase this build cannot interpret is not knowably "parked at
        // Pending"; do not inflate the gated gauge with it.
        Some(SnapshotPhase::Unknown(_)) => false,
    };
    if !parked {
        return false;
    }
    s.status.as_ref().is_some_and(|st| {
        st.conditions.iter().any(|c| {
            c.type_ == crate::consts::READY_CONDITION
                && c.reason == crate::consts::REPOSITORY_NOT_READY_REASON
        })
    })
}

/// Reduce a Snapshot set to the gated population per (namespace, policy). Pure;
/// output sorted for deterministic tests.
fn gated_snapshot_counts(snapshots: &[Arc<Snapshot>]) -> Vec<GatedSnapshots> {
    use std::collections::HashMap;
    let mut counts: HashMap<(String, Option<String>), i64> = HashMap::new();
    for s in snapshots {
        if !snapshot_gated(s) {
            continue;
        }
        let policy = s.spec.policy_ref.as_ref().map(|p| p.name.clone());
        *counts
            .entry((s.namespace().unwrap_or_default(), policy))
            .or_default() += 1;
    }
    let mut out: Vec<GatedSnapshots> = counts
        .into_iter()
        .map(|((namespace, policy), count)| GatedSnapshots {
            namespace,
            policy,
            count,
        })
        .collect();
    out.sort_by(|a, b| (&a.namespace, &a.policy).cmp(&(&b.namespace, &b.policy)));
    out
}

/// Whether a `Snapshot` is currently queued behind its repository's mover-Job
/// pool: `RepositorySlotAvailable=False`.
///
/// Keyed on the CONDITION alone, not on the phase. The condition is written and
/// cleared by exactly one place (the pool gate), whereas `Pending` is shared by
/// half a dozen unrelated waits — so a phase check here would silently count
/// runs held by preflight, staging or a not-Ready repository as pool queueing.
/// Pure so the counting rule is unit-tested off-OTel.
fn waiting_for_slot(s: &Snapshot) -> bool {
    let Some(st) = s.status.as_ref() else {
        return false;
    };
    // A TERMINAL run is not queued, whatever its conditions say. This is a
    // bound, not a belt-and-braces check: if the Job-creation status patch fails
    // AFTER `apply_mover_objects` succeeded, the Snapshot keeps a stale
    // `RepositorySlotAvailable=False` and can never shed it — the next reconcile
    // finds the Job already exists and returns long before the pool gate, so the
    // heal never runs again. Without this the gauge would emit `1` for that run
    // forever, including well past `Succeeded`, contradicting its own "the
    // series drains to absence" contract and holding a queue-depth alert on.
    //
    // Uses `SnapshotPhase::is_terminal` rather than a local `matches!` so the
    // partition stays in ONE exhaustive place: a new phase must be classified
    // there (and `Unknown` deliberately counts as not-terminal, so a newer
    // operator's genuinely-queued run stays visible).
    if st.phase.as_ref().is_some_and(|p| p.is_terminal()) {
        return false;
    }
    st.conditions.iter().any(|c| {
        c.type_ == crate::consts::REPOSITORY_SLOT_AVAILABLE_CONDITION && c.status == "False"
    })
}

/// Attributes for `kopiur_snapshot_waiting_for_slot`: the repository the run is
/// queued behind (from the park-time `status.resolved.repository` pin, or the
/// conservative "unknown" bucket) plus the Snapshot's own identity.
///
/// `name` is included even though the repository is what an operator alerts on:
/// this is a per-CR gauge (hence the SINGULAR metric name), and without the CR's
/// name every queued Snapshot in one namespace would emit the SAME attribute
/// set — an observable gauge keeps one point per attribute set, so the series
/// would read `1` whether one run or fifty were queued, and `sum by
/// (repository)` could never be the queue depth it is documented to be.
fn waiting_for_slot_attrs(s: &Snapshot) -> Vec<KeyValue> {
    let pinned = s
        .status
        .as_ref()
        .and_then(|st| st.resolved.as_ref())
        .and_then(|r| r.repository.as_ref());
    let (kind, repository) = match pinned {
        Some(r) => (
            match r.kind {
                RepositoryKind::Repository => "Repository",
                RepositoryKind::ClusterRepository => "ClusterRepository",
            },
            r.name.clone(),
        ),
        None => ("unknown", "unknown".to_string()),
    };
    vec![
        KeyValue::new("repository_kind", kind),
        KeyValue::new("repository", repository),
        KeyValue::new("namespace", s.namespace().unwrap_or_default()),
        KeyValue::new("name", s.name_any()),
    ]
}

/// `kind`/`namespace`/`name` attributes for the repository breaker gauges,
/// matching `kopiur_resource_phase` (a `ClusterRepository` gets `namespace=""`).
fn repo_health_attrs(kind: &'static str, ns: &str, name: &str) -> [KeyValue; 3] {
    [
        KeyValue::new("kind", kind),
        KeyValue::new("namespace", ns.to_string()),
        KeyValue::new("name", name.to_string()),
    ]
}

/// Value for `kopiur_repository_consecutive_backend_failures`: `Some` whenever
/// health status exists (the probe has run), defaulting an unset counter to 0 —
/// a recovered repository's explicit 0 is informative, while a repository whose
/// probe never ran is genuinely unknown and gets no series. Pure so the
/// emission rule is unit-tested off-OTel.
fn repo_consecutive_backend_failures(
    health: Option<&kopiur_api::repository::RepositoryHealthStatus>,
) -> Option<i64> {
    health.map(|h| h.consecutive_probe_failures.unwrap_or(0))
}

/// Value for `kopiur_repository_breaker_open_since_timestamp_seconds`: `Some`
/// (the `firstFailureAt` unix seconds) ONLY while the breaker is open — phase
/// `Degraded` AND `BackendReachable=False` — so the series exists exactly for
/// the open window and disappears on recovery. Pure so the open-window rule is
/// unit-tested off-OTel.
fn breaker_open_since(
    phase: Option<&kopiur_api::RepositoryPhase>,
    health: Option<&kopiur_api::repository::RepositoryHealthStatus>,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<i64> {
    if phase != Some(&kopiur_api::RepositoryPhase::Degraded) {
        return None;
    }
    let backend_unreachable = conditions
        .iter()
        .any(|c| c.type_ == crate::consts::BACKEND_REACHABLE_CONDITION && c.status == "False");
    if !backend_unreachable {
        return None;
    }
    health?
        .first_failure_at
        .as_deref()
        .and_then(parse_unix_seconds)
}

/// The `reason` label for `kopiur_repository_breaker_open`: `Some` exactly for
/// the same open window as [`breaker_open_since`] (phase `Degraded` +
/// `BackendReachable=False`), carrying the failure kind so alerting can
/// distinguish a hard outage (`unreachable`/`vanished` — backups, replication
/// AND maintenance paused) from the self-healing slow-connect spiral
/// (`timed_out` — maintenance keeps running, deadline escalation is automatic;
/// issues #413/#414). Label values match `ProbeFailureKind::label()`; a reason
/// this build has never seen maps to `other` rather than an unbounded label.
fn breaker_open_reason(
    phase: Option<&kopiur_api::RepositoryPhase>,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<&'static str> {
    if phase != Some(&kopiur_api::RepositoryPhase::Degraded) {
        return None;
    }
    let c = conditions
        .iter()
        .find(|c| c.type_ == crate::consts::BACKEND_REACHABLE_CONDITION && c.status == "False")?;
    Some(match c.reason.as_str() {
        r if r == crate::consts::BACKEND_UNREACHABLE_REASON => {
            crate::health::ProbeFailureKind::Unreachable.label()
        }
        r if r == crate::consts::REPOSITORY_VANISHED_REASON => {
            crate::health::ProbeFailureKind::Vanished.label()
        }
        r if r == crate::consts::PROBE_DEADLINE_EXCEEDED_REASON => {
            crate::health::ProbeFailureKind::TimedOut.label()
        }
        _ => "other",
    })
}

#[cfg(test)]
mod tests;
