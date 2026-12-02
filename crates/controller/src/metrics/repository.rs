//! Repository instruments (health probe, circuit breaker, `spec.seed`, catalog
//! gauges) plus restore and maintenance outcomes, and their recording methods
//! on [`Metrics`].

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Gauge, Meter};

use super::{Metrics, SeedOutcomeLabel, ns_name};

/// Repository business metrics (health probe, breaker, seed, catalog gauges)
/// plus the restore and maintenance outcomes.
#[derive(Clone)]
pub(super) struct RepositoryInstruments {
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
    restore_repository_retries: Counter<u64>,
    maintenance_reclaimed_bytes: Gauge<i64>,
}

impl RepositoryInstruments {
    /// Build every instrument of this family on the shared meter.
    pub(super) fn new(m: &Meter) -> Self {
        let restore_repository_retries = m
            .u64_counter("kopiur_restore_repository_retries")
            .with_description(
                "Restore attempts that failed because the repository was unreachable and \
                 were scheduled to run again.",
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

    /// Count a backend health-probe alert (raised only after the debounce). `kind`
    /// is the repository kind (`Repository`/`ClusterRepository`); `outcome` is
    /// `vanished` or `unreachable`. Mirrors the `BackendReachable` condition reason.
    pub fn inc_health_probe_failure(&self, ns: &str, name: &str, kind: &str, outcome: &str) {
        self.repository.health_probe_failures.add(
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
        self.repository.breaker_trips.add(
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
        self.repository.repository_seeds.add(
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
        self.repository
            .repo_size_bytes
            .record(bytes, &ns_name(ns, name));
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
            self.repository.repo_snapshot_count.record(v, &labels);
        }
        if let Some(v) = discovered {
            self.repository.repo_discovered_backups.record(v, &labels);
        }
        if let Some(v) = foreign {
            self.repository.repo_foreign_snapshots.record(v, &labels);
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
        self.repository.repo_maintenance_configured.record(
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
        self.repository
            .restore_duration_seconds
            .record(seconds, &ns_name(ns, name));
    }

    /// Set the last full-maintenance reclaimed-bytes gauge.
    pub fn set_maintenance_reclaimed_bytes(&self, ns: &str, name: &str, bytes: i64) {
        self.repository
            .maintenance_reclaimed_bytes
            .record(bytes, &ns_name(ns, name));
    }
}
