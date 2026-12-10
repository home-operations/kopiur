//! Repository instruments (health probe, circuit breaker, `spec.seed`, catalog
//! gauges) plus restore and maintenance outcomes, and their recording methods
//! on [`Metrics`].

use opentelemetry::metrics::{Counter, Meter};

use kopiur_api::{Maintenance, Restore};

use super::bound::{BoundCounter, BoundGauge, Identity, Owned, Registry};
use super::{Metrics, SeedOutcomeLabel};

/// Repository business metrics (health probe, breaker, seed, catalog gauges)
/// plus the restore and maintenance outcomes.
///
/// Every per-object series here is bound to its object's lifetime by
/// [`super::bound`]: a deleted repository, Restore or Maintenance takes its
/// series with it instead of exporting its last value until a restart.
#[derive(Clone)]
pub(super) struct RepositoryInstruments {
    health_probe_failures: BoundCounter,
    breaker_trips: BoundCounter,
    repository_seeds: BoundCounter,

    // Repository business metrics.
    repo_size_bytes: BoundGauge,
    repo_snapshot_count: BoundGauge,
    repo_discovered_backups: BoundGauge,
    repo_foreign_snapshots: BoundGauge,
    repo_maintenance_configured: BoundGauge,

    // Restore + maintenance.
    restore_duration_seconds: BoundGauge,
    restore_repository_retries: Counter<u64>,
    maintenance_reclaimed_bytes: BoundGauge,
}

impl RepositoryInstruments {
    /// Build every instrument of this family on the shared meter.
    pub(super) fn new(m: &Meter, bound: &Registry) -> Self {
        let restore_repository_retries = m
            .u64_counter("kopiur_restore_repository_retries")
            .with_description(
                "Restore attempts that failed because the repository was unreachable and \
                 were scheduled to run again.",
            )
            .build();
        let health_probe_failures = BoundCounter::new(
            bound,
            "kopiur_repository_health_probe_failures",
            "Backend health-probe alerts, by kind and outcome (vanished = backend reachable \
             but repository missing; unreachable = backend, mount or auth failure; \
             timed_out = probe Job hit its deadline).",
            Identity::KindNamespaceName,
        );
        let breaker_trips = BoundCounter::new(
            bound,
            "kopiur_repository_breaker_trips",
            "Times a repository went Degraded after exceeding \
             spec.health.probe.failureThreshold, by kind, namespace, name, and probe_kind \
             (vanished|unreachable|timed_out). Backups and replication pause until it \
             recovers.",
            Identity::KindNamespaceName,
        );
        let repository_seeds = BoundCounter::new(
            bound,
            "kopiur_repository_seed",
            "spec.seed outcomes, by mode (blob = copy from a mirror backend; migrate = \
             copy from another repository) and outcome (seeded|already_initialized|failed).",
            Identity::KindNamespaceName,
        );
        let repo_size_bytes = BoundGauge::new(
            bound,
            "kopiur_repo_size_bytes",
            "Logical bytes under management (sum of the latest snapshot per source).",
            Identity::NamespaceName,
        );
        let repo_snapshot_count = BoundGauge::new(
            bound,
            "kopiur_repo_snapshot_count",
            "Number of snapshots in the repository.",
            Identity::NamespaceName,
        );
        let repo_discovered_backups = BoundGauge::new(
            bound,
            "kopiur_repo_discovered_snapshots",
            "Number of backups discovered in the repository catalog.",
            Identity::NamespaceName,
        );
        let repo_foreign_snapshots = BoundGauge::new(
            bound,
            "kopiur_repo_foreign_snapshots",
            "Snapshots in the repository that belong to another cluster \
             (identityDefaults.cluster).",
            Identity::NamespaceName,
        );
        let repo_maintenance_configured = BoundGauge::new(
            bound,
            "kopiur_repository_maintenance_configured",
            "1 if a Maintenance CR covers the repository, 0 otherwise. Without \
             maintenance, storage is never reclaimed.",
            Identity::KindNamespaceName,
        );
        let restore_duration_seconds = BoundGauge::new(
            bound,
            "kopiur_restore_duration_seconds",
            "Wall-clock duration in seconds of the last restore Job.",
            Identity::NamespaceName,
        );
        let maintenance_reclaimed_bytes = BoundGauge::new(
            bound,
            "kopiur_maintenance_last_reclaimed_bytes",
            "Bytes reclaimed by the last full maintenance run.",
            Identity::NamespaceName,
        );
        Self {
            health_probe_failures,
            breaker_trips,
            repository_seeds,
            repo_size_bytes,
            repo_snapshot_count,
            repo_discovered_backups,
            repo_foreign_snapshots,
            repo_maintenance_configured,
            restore_duration_seconds,
            restore_repository_retries,
            maintenance_reclaimed_bytes,
        }
    }
}

impl Metrics {
    /// Count a restore attempt that failed because the repository was
    /// unreachable and will be retried (#813). A steadily rising rate while the
    /// repository reads `Ready` means the mover cannot reach a backend the
    /// controller can.
    pub fn inc_restore_repository_retries(&self, namespace: &str) {
        self.repository.restore_repository_retries.add(
            1,
            &[opentelemetry::KeyValue::new(
                "namespace",
                namespace.to_string(),
            )],
        );
    }

    /// Count a backend health-probe alert (raised only after the debounce) on
    /// `repo` (`Repository`/`ClusterRepository`, the `kind` label). `outcome` is
    /// `vanished` or `unreachable`. Mirrors the `BackendReachable` condition
    /// reason. Bound to the repository's lifetime.
    pub fn inc_health_probe_failure<K: Owned>(&self, repo: &K, outcome: &str) {
        self.repository
            .health_probe_failures
            .add(repo, 1, vec![("outcome", outcome.to_string())]);
    }

    /// Count a circuit-breaker opening (#345 M4): `repo` transitioned to
    /// `Degraded` because the backend probe exceeded `failureThreshold` under
    /// `onFailure: Degrade`. Fired on the TRANSITION only (never on re-confirmed
    /// failures while already open). `probe_kind` is `vanished`/`unreachable`
    /// ([`crate::health::ProbeFailureKind::label`]), matching the
    /// health-probe-failure `outcome` label so the two counters join. Bound to
    /// the repository's lifetime.
    pub fn inc_breaker_trip<K: Owned>(&self, repo: &K, probe_kind: &str) {
        self.repository
            .breaker_trips
            .add(repo, 1, vec![("probe_kind", probe_kind.to_string())]);
    }

    /// Count one `spec.seed` outcome on `repo`'s bootstrap (#380). `mode` and
    /// `outcome` are closed sets — [`kopiur_api::seed::SeedMode::as_str`] and
    /// [`SeedOutcomeLabel::as_str`] — so neither label can grow an unbounded
    /// cardinality from a free string. Bound to the repository's lifetime.
    pub fn inc_repository_seed<K: Owned>(
        &self,
        repo: &K,
        mode: kopiur_api::seed::SeedMode,
        outcome: SeedOutcomeLabel,
    ) {
        self.repository.repository_seeds.add(
            repo,
            1,
            vec![
                ("mode", mode.as_str().to_string()),
                ("outcome", outcome.as_str().to_string()),
            ],
        );
    }

    // ---- repository / restore / maintenance --------------------------------

    /// Set `repo`'s size gauge.
    pub fn set_repo_size_bytes<K: Owned>(&self, repo: &K, bytes: i64) {
        self.repository.repo_size_bytes.record(repo, bytes);
    }

    /// Set `repo`'s snapshot-count, discovered-backup, and foreign-snapshot
    /// gauges (`foreign`: multi-cluster shared repo,
    /// `status.catalog.foreignSnapshotCount`). A `None` leaves that gauge as it
    /// was.
    pub fn set_repo_catalog<K: Owned>(
        &self,
        repo: &K,
        snapshot_count: Option<i64>,
        discovered: Option<i64>,
        foreign: Option<i64>,
    ) {
        let r = &self.repository;
        for (gauge, value) in [
            (&r.repo_snapshot_count, snapshot_count),
            (&r.repo_discovered_backups, discovered),
            (&r.repo_foreign_snapshots, foreign),
        ] {
            if let Some(v) = value {
                gauge.record(repo, v);
            }
        }
    }

    /// Set `repo`'s maintenance-configured gauge: 1 if a `Maintenance` CR
    /// covers it, 0 otherwise. Labelled `{kind, namespace, name}`; `namespace`
    /// is empty for a cluster-scoped `ClusterRepository`.
    pub fn set_repository_maintenance_configured<K: Owned>(&self, repo: &K, configured: bool) {
        self.repository
            .repo_maintenance_configured
            .record(repo, configured as i64);
    }

    /// Set `restore`'s last-run duration gauge. Bound to the Restore's
    /// lifetime (a per-run object).
    pub fn set_restore_duration(&self, restore: &Restore, seconds: i64) {
        self.repository
            .restore_duration_seconds
            .record(restore, seconds);
    }

    /// Set the last full-maintenance reclaimed-bytes gauge for `maintenance`.
    pub fn set_maintenance_reclaimed_bytes(&self, maintenance: &Maintenance, bytes: i64) {
        self.repository
            .maintenance_reclaimed_bytes
            .record(maintenance, bytes);
    }
}
