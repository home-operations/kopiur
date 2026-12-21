//! Store-backed observable gauges: series re-derived from the controllers'
//! reflector stores at collection time, so a series exists iff its CR does.

use kube::ResourceExt;
use kube::runtime::reflector::Store;
use opentelemetry::KeyValue;
use opentelemetry::metrics::Meter;

use kopiur_api::repository::CatalogCoverage;
use kopiur_api::{
    ClusterRepository, Maintenance, PhaseLabel, Repository, Restore, Snapshot, SnapshotPolicy,
    SnapshotSchedule,
};

use super::Metrics;

pub(super) mod policy;
pub(super) mod repository;
pub(super) mod snapshot;
pub(super) mod verify;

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
    /// The `SnapshotPolicy` controller's reflector cache.
    pub policies: Store<SnapshotPolicy>,
    /// The `SnapshotSchedule` controller's reflector cache.
    pub schedules: Store<SnapshotSchedule>,
    /// The `Maintenance` controller's reflector cache (not the shared
    /// informer: see `controllers::spawn_all`).
    pub maintenances: Store<Maintenance>,
}

impl ResourceStores {
    /// Seven writer-less, permanently empty stores: the starting point for a
    /// caller (or a test) that only has some of them. A series bound to a kind
    /// whose store is empty is never exported.
    pub fn empty() -> Self {
        ResourceStores {
            snapshots: kube::runtime::reflector::store().0,
            repositories: kube::runtime::reflector::store().0,
            cluster_repositories: kube::runtime::reflector::store().0,
            restores: kube::runtime::reflector::store().0,
            policies: kube::runtime::reflector::store().0,
            schedules: kube::runtime::reflector::store().0,
            maintenances: kube::runtime::reflector::store().0,
        }
    }
}

impl Metrics {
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
        register_catalog_coverage(m, &stores);
        register_resource_phase(m, &stores);
        snapshot::register_snapshot_size(m, &stores);
        snapshot::register_snapshot_files(m, &stores);
        snapshot::register_snapshot_duration(m, &stores);
        snapshot::register_snapshot_last_success(m, &stores);
        policy::register_policy_last_backup_timestamp(m, &stores);
        policy::register_policy_last_backup_duration(m, &stores);
        policy::register_policy_last_backup_size(m, &stores);
        policy::register_policy_last_backup_files(m, &stores);
        policy::register_policy_backup_health(m, &stores);
        snapshot::register_deletions_pending_external(m, &stores);
        snapshot::register_deletions_held(m, &stores);
        policy::register_policy_consecutive_failures(m, &stores);
        policy::register_policy_snapshots_live(m, &stores);
        snapshot::register_snapshot_gated(m, &stores);
        snapshot::register_snapshot_waiting_for_slot(m, &stores);
        verify::register_verify_waiting_for_slot(m, &stores);
        repository::register_repository_consecutive_failures(m, &stores);
        repository::register_breaker_open_since(m, &stores);
        repository::register_breaker_open(m, &stores);
        // The object-bound series (`metrics::bound`): every bound instrument
        // enrolled itself in this registry when it was built.
        self.bound.register_all(m, &std::sync::Arc::new(stores));
    }
}

// Catalog coverage per repository (#476): 1 on the state matching
// `status.catalog.coverage` as of the last scan. Store-backed like the
// phase gauge — the series exists iff the CR does, so a `state="partial"`
// alert resolves when its repository is deleted — and only the ACTIVE
// state is emitted. Never scanned, or a state this build does not know
// (`Unknown`, a newer operator's write), emits nothing rather than
// minting an unbounded label.
fn register_catalog_coverage(m: &Meter, stores: &ResourceStores) {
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
fn register_resource_phase(m: &Meter, stores: &ResourceStores) {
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
