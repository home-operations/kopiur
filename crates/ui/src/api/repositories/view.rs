//! **Pure** projections of `Repository`/`ClusterRepository` into the table row
//! and the detail view, and of their status sub-objects.

use std::sync::Arc;

use k8s_openapi::api::batch::v1::Job;

use kopiur_api::backend::{BackendRef, ServerLogin, ServerUrl};
use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::{RepositoryKind, RepositoryMode};
use kopiur_api::expand::label_selector_string;
use kopiur_api::gates::GateScope;
use kopiur_api::repository::{AnyRepository, CatalogCoverage};
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, SnapshotPolicy,
    SnapshotReplication, SnapshotSchedule,
};
use kopiur_ui_model::views::{
    AdmittedNamespacesView, CatalogCoverageView, CatalogView, HealthProbeView,
    RepositoryAccessView, RepositoryDetail, RepositorySummary, SeedView, ServerView, SessionInfo,
};

use crate::api::graph::repository_health;
use crate::api::maintenance::maintenance_row;
use crate::api::policies::writes_into;
use crate::api::{RepositoryKindPath, conditions_view, failing_since, gate_hits, repo_phase_view};
use crate::browse::session_pool::session_expiry;
use crate::config::WireLimits;

use super::related::{
    covering_maintenance, policies_writing_into, replications_from, replications_into,
    schedules_firing,
};

/// **Pure.** `spec.mode` as the string every other kopiur front end prints.
///
/// An exhaustive `match` rather than `format!("{mode:?}")`, producing the same
/// two strings: `kopiur_ops::status` builds the CLI's `MODE` column with the
/// `Debug` spelling (`crates/ops/src/status/build.rs`), `/api/v1/status` ships that
/// report verbatim, and this row has to agree with both — but a `Debug` call
/// would let a third variant ship a new string with no compile error, and the
/// agreement is the whole point. `mode_is_the_string_status_and_the_cli_print`
/// pins the two against each other.
///
/// A second spelling here would mean one API answering `mode` two ways, which is
/// the collision this replaced.
///
/// How clients *reach* the repository is `access`, a separate field:
/// access path and access rights are independent, and a read-only repository
/// can be either.
pub(super) fn mode_label(mode: RepositoryMode) -> String {
    match mode {
        RepositoryMode::ReadWrite => "ReadWrite",
        RepositoryMode::ReadOnly => "ReadOnly",
    }
    .to_string()
}

/// **Pure.** One repository of either kind as a table row.
///
/// Every shared fact is read through [`AnyRepository`]; the one kind-only fact,
/// a ClusterRepository's `admits`, is matched here. `kind` and `kind_path` are
/// both derived from the one [`RepositoryKind`], never written out side by
/// side: the display kind and the URL segment differ in case and punctuation,
/// and a row whose link disagreed with its own label is exactly the mismatch
/// `RepositoryKindPath` exists to end.
pub fn view_any_repository(repo: AnyRepository<'_>) -> RepositorySummary {
    let conditions = repo.conditions();
    let stats = repo.storage_stats();
    let gates = gate_hits(conditions, GateScope::covers_repository);
    let phase = repo.phase();
    let kind = repo.kind();
    RepositorySummary {
        kind: kind.kind_str().to_string(),
        kind_path: RepositoryKindPath::from_kind(kind).as_path().to_string(),
        name: repo.name().to_string(),
        namespace: repo.namespace().map(str::to_string),
        phase: phase.map(repo_phase_view),
        health: repository_health(phase, repo.suspend(), &gates),
        backend: Some(
            repo.backend_status()
                .unwrap_or_else(|| repo.spec_backend().kind_str())
                .to_string(),
        ),
        mode: mode_label(repo.mode()),
        access: access_view(repo),
        suspended: repo.suspend(),
        snapshot_count: stats.and_then(|s| s.snapshot_count),
        total_size_bytes: stats.and_then(|s| s.total_size_bytes),
        index_blob_count: stats.and_then(|s| s.index_blob_count),
        last_observed_at: stats.and_then(|s| s.last_observed_at.clone()),
        server_endpoint: repo.server_status().and_then(|s| s.endpoint.clone()),
        admits: match repo {
            AnyRepository::Namespaced(_) => None,
            AnyRepository::Cluster(c) => Some(admits(&c.spec.allowed_namespaces)),
        },
        failing_since: failing_since(conditions),
    }
}

/// **Pure.** How movers reach the repository. A malformed address or login is left
/// out rather than repeated: the operator refuses it with the reason, and an address
/// may hold a password.
fn access_view(repo: AnyRepository<'_>) -> RepositoryAccessView {
    match repo.spec_backend().split() {
        BackendRef::Direct(_) if repo.server_configured() => RepositoryAccessView::HostsWebUi,
        BackendRef::Direct(_) => RepositoryAccessView::Direct,
        BackendRef::Server(server) => RepositoryAccessView::KopiaServer {
            url: ServerUrl::parse(&server.url).ok().map(|u| u.to_string()),
            login: ServerLogin::new(&server.login.username, &server.login.hostname)
                .ok()
                .map(|l| l.to_string()),
        },
    }
}

/// **Pure.** One namespaced `Repository` as a table row.
pub fn view_repository(repo: &Repository) -> RepositorySummary {
    view_any_repository(repo.into())
}

/// **Pure.** One `ClusterRepository` as a table row.
pub fn view_cluster_repository(repo: &ClusterRepository) -> RepositorySummary {
    view_any_repository(repo.into())
}

/// **Pure.** Which namespaces the spec admits — exact, unlike the status
/// count, whose `-1`/`0` sentinels are not counts.
pub(super) fn admits(allowed: &AllowedNamespaces) -> AdmittedNamespacesView {
    match allowed {
        AllowedNamespaces::All(true) => AdmittedNamespacesView::All,
        AllowedNamespaces::All(false) => AdmittedNamespacesView::None,
        AllowedNamespaces::List(names) => AdmittedNamespacesView::Listed {
            count: u32::try_from(names.len()).unwrap_or(u32::MAX),
        },
        AllowedNamespaces::Selector(selector) => AdmittedNamespacesView::Selector {
            selector: label_selector_string(selector),
        },
    }
}

/// **Pure.** Everything the detail screen shows, given the objects around this
/// repository.
///
/// `key` is the repository's [`repo_key`] — the one string every "does this
/// point at me?" comparison here joins on.
///
/// [`repo_key`]: kopiur_api::common::repo_key
#[allow(clippy::too_many_arguments)]
pub fn view_detail(
    summary: RepositorySummary,
    key: &str,
    kind: RepositoryKind,
    identity_cluster: Option<String>,
    catalog: Option<CatalogView>,
    health: Option<HealthProbeView>,
    server: Option<ServerView>,
    seed: Option<SeedView>,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    policies: &[Arc<SnapshotPolicy>],
    snapshot_replications: &[Arc<SnapshotReplication>],
    repository_replications: &[Arc<RepositoryReplication>],
    maintenances: &[Arc<Maintenance>],
    schedules: &[Arc<SnapshotSchedule>],
    sessions: Vec<SessionInfo>,
) -> RepositoryDetail {
    let name = summary.name.clone();
    let writing: Vec<&Arc<SnapshotPolicy>> =
        policies.iter().filter(|p| writes_into(p, key)).collect();
    RepositoryDetail {
        identity_cluster,
        catalog,
        health,
        server,
        seed,
        maintenance: covering_maintenance(maintenances, kind, &name, summary.namespace.as_deref())
            .map(|m| maintenance_row(&m)),
        gates: gate_hits(conditions, GateScope::covers_repository),
        conditions: conditions_view(conditions),
        policies: policies_writing_into(policies, key),
        schedules: schedules_firing(schedules, &writing),
        replications_out: replications_from(snapshot_replications, repository_replications, key),
        replications_in: replications_into(snapshot_replications, key),
        sessions,
        summary,
    }
}

/// **Pure.** A found session Job as the SPA's session record.
///
/// `pod` is left unset: naming it needs a `pods` LIST the read API does not
/// perform, and the browse endpoints (which do exec into the pod) resolve it
/// themselves. `reused` is always true — a session the detail screen *finds* is
/// by definition one that already existed.
pub(super) fn session_info(job: &Job, limits: WireLimits) -> SessionInfo {
    SessionInfo {
        namespace: job.metadata.namespace.clone().unwrap_or_default(),
        job: job.metadata.name.clone().unwrap_or_default(),
        pod: None,
        reused: true,
        expires_at: session_expiry(job),
        download_max_bytes: limits.download_max_bytes,
        manifest_max_bytes: limits.manifest_max_bytes,
    }
}

/// **Pure.** `Repository.status.catalog` as the wire view.
pub(super) fn catalog_view(c: &kopiur_api::repository::CatalogStatus) -> CatalogView {
    CatalogView {
        discovered_backup_count: c.discovered_backup_count,
        foreign_snapshot_count: c.foreign_snapshot_count,
        last_refresh_at: c.last_refresh_at.clone(),
        coverage: c.coverage.as_ref().map(catalog_coverage_view),
    }
}

/// **Pure.** `status.catalog.coverage` onto the wire enum. Exhaustive; `Unknown`
/// carries the operator's string verbatim.
fn catalog_coverage_view(c: &CatalogCoverage) -> CatalogCoverageView {
    match c {
        CatalogCoverage::Complete => CatalogCoverageView::Complete,
        CatalogCoverage::Capped => CatalogCoverageView::Capped,
        CatalogCoverage::Partial => CatalogCoverageView::Partial,
        CatalogCoverage::Unknown(raw) => CatalogCoverageView::Unknown { raw: raw.clone() },
    }
}

/// **Pure.** `Repository.status.health` as the wire view.
pub(super) fn health_view(h: &kopiur_api::repository::RepositoryHealthStatus) -> HealthProbeView {
    HealthProbeView {
        last_probe_at: h.last_probe_at.clone(),
        last_healthy_at: h.last_healthy_at.clone(),
        consecutive_probe_failures: h.consecutive_probe_failures,
    }
}

/// **Pure.** `Repository.status.server` as the wire view. The generated Secret
/// reference is deliberately dropped: the UI never names a credential.
pub(super) fn server_view(s: &kopiur_api::server::ServerStatus) -> ServerView {
    ServerView {
        endpoint: s.endpoint.clone(),
        read_only: s.read_only,
        auth_mode: s.auth_mode.clone(),
    }
}

/// **Pure.** `Repository.status.seed` as the wire view.
pub(super) fn seed_view(s: &kopiur_api::seed::SeedStatus) -> SeedView {
    SeedView {
        mode: s.mode.as_ref().map(|m| format!("{m:?}")),
        source: s.source.clone(),
        seeded_at: s.seeded_at.clone(),
        snapshots_copied: s.snapshot_count,
    }
}
