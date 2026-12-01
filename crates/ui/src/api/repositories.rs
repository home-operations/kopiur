//! The repository endpoints: the fleet list and per-repository detail, covering
//! both `Repository` and `ClusterRepository`.
//!
//! # One row shape for two kinds
//!
//! `Repository` and `ClusterRepository` have separate CRDs — one namespaced, one
//! not — but the same story to tell, so both project onto
//! [`RepositorySummary`]. The kind survives as a field rather than as two
//! endpoints, because a fleet view that made the user look in two places for
//! "my repositories" would be answering the CRD's question instead of theirs.

use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use k8s_openapi::api::batch::v1::Job;

use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::{RepositoryKind, RepositoryMode, repo_key};
use kopiur_api::expand::label_selector_string;
use kopiur_api::gates::GateScope;
use kopiur_api::repository::CatalogCoverage;
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryPhase, RepositoryReplication,
    SnapshotPolicy, SnapshotReplication, SnapshotSchedule,
};
use kopiur_ui_model::graph::GateHit;
use kopiur_ui_model::views::{
    AdmittedNamespacesView, CatalogCoverageView, CatalogView, HealthProbeView, PolicyRef,
    ReplicationKind, ReplicationRef, RepositoryDetail, RepositorySummary, ScheduleRow, SeedView,
    ServerView, SessionInfo,
};

use crate::AppState;
use crate::api::graph::repository_health;
use crate::api::maintenance::maintenance_row;
use crate::api::policies::writes_into;
use crate::api::problem::{ApiError, problem};
use crate::api::schedules::{fires_policy, schedule_row};
use crate::api::{
    NamespaceQuery, RepositoryKindPath, UiPath, UiQuery, client_for, conditions_view,
    covering_maintenances, failing_since, gate_hits, ops_ctx, repo_phase_view,
};
use crate::auth::CurrentIdentity;
use crate::browse::session_pool::session_expiry;
use crate::config::WireLimits;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/repositories", get(list))
        .route("/repositories/{kind}/{name}", get(detail))
}

/// The fields of a repository the two CRDs share, gathered so one projection can
/// serve both without a trait.
struct RepoFacts<'a> {
    kind: RepositoryKind,
    name: String,
    namespace: Option<String>,
    phase: Option<&'a RepositoryPhase>,
    backend: Option<String>,
    mode: RepositoryMode,
    server_configured: bool,
    suspended: bool,
    snapshot_count: Option<i64>,
    total_size_bytes: Option<i64>,
    index_blob_count: Option<i64>,
    last_observed_at: Option<String>,
    server_endpoint: Option<String>,
    admits: Option<AdmittedNamespacesView>,
    failing_since: Option<String>,
}

/// **Pure.** `spec.mode` as the string every other kopiur front end prints.
///
/// An exhaustive `match` rather than `format!("{mode:?}")`, producing the same
/// two strings: `kopiur_ops::status` builds the CLI's `MODE` column with the
/// `Debug` spelling (`crates/ops/src/status.rs`), `/api/v1/status` ships that
/// report verbatim, and this row has to agree with both — but a `Debug` call
/// would let a third variant ship a new string with no compile error, and the
/// agreement is the whole point. `mode_is_the_string_status_and_the_cli_print`
/// pins the two against each other.
///
/// A second spelling here would mean one API answering `mode` two ways, which is
/// the collision this replaced.
///
/// How clients *reach* the repository is `server_backed`, a separate field:
/// access path and access rights are independent, and a read-only repository
/// can be either.
fn mode_label(mode: RepositoryMode) -> String {
    match mode {
        RepositoryMode::ReadWrite => "ReadWrite",
        RepositoryMode::ReadOnly => "ReadOnly",
    }
    .to_string()
}

/// **Pure.** The shared projection.
///
/// `kind` and `kind_path` are both derived from the one [`RepositoryKind`] on
/// [`RepoFacts`], never written out side by side: the display kind and the URL
/// segment differ in case and punctuation, and a row whose link disagreed with
/// its own label is exactly the mismatch `RepositoryKindPath` exists to end.
fn summary_from(facts: &RepoFacts<'_>, gates: &[GateHit]) -> RepositorySummary {
    RepositorySummary {
        kind: facts.kind.kind_str().to_string(),
        kind_path: RepositoryKindPath::from_kind(facts.kind)
            .as_path()
            .to_string(),
        name: facts.name.clone(),
        namespace: facts.namespace.clone(),
        phase: facts.phase.map(repo_phase_view),
        health: repository_health(facts.phase, facts.suspended, gates),
        backend: facts.backend.clone(),
        mode: mode_label(facts.mode),
        server_backed: facts.server_configured,
        suspended: facts.suspended,
        snapshot_count: facts.snapshot_count,
        total_size_bytes: facts.total_size_bytes,
        index_blob_count: facts.index_blob_count,
        last_observed_at: facts.last_observed_at.clone(),
        server_endpoint: facts.server_endpoint.clone(),
        admits: facts.admits.clone(),
        failing_since: facts.failing_since.clone(),
    }
}

/// **Pure.** One namespaced `Repository` as a table row.
pub fn view_repository(repo: &Repository) -> RepositorySummary {
    let status = repo.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    let stats = status.and_then(|s| s.storage_stats.as_ref());
    let facts = RepoFacts {
        kind: RepositoryKind::Repository,
        name: repo.metadata.name.clone().unwrap_or_default(),
        namespace: repo.metadata.namespace.clone(),
        phase: status.and_then(|s| s.phase.as_ref()),
        backend: status
            .and_then(|s| s.backend.clone())
            .or_else(|| Some(repo.spec.backend.kind_str().to_string())),
        mode: repo.spec.mode,
        server_configured: repo.spec.server.is_some(),
        suspended: repo.spec.suspend,
        snapshot_count: stats.and_then(|s| s.snapshot_count),
        total_size_bytes: stats.and_then(|s| s.total_size_bytes),
        index_blob_count: stats.and_then(|s| s.index_blob_count),
        last_observed_at: stats.and_then(|s| s.last_observed_at.clone()),
        server_endpoint: status
            .and_then(|s| s.server.as_ref())
            .and_then(|s| s.endpoint.clone()),
        admits: None,
        failing_since: failing_since(conditions),
    };
    summary_from(&facts, &gate_hits(conditions, GateScope::covers_repository))
}

/// **Pure.** One `ClusterRepository` as a table row.
pub fn view_cluster_repository(repo: &ClusterRepository) -> RepositorySummary {
    let status = repo.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    let stats = status.and_then(|s| s.storage_stats.as_ref());
    let facts = RepoFacts {
        kind: RepositoryKind::ClusterRepository,
        name: repo.metadata.name.clone().unwrap_or_default(),
        namespace: None,
        phase: status.and_then(|s| s.phase.as_ref()),
        backend: status
            .and_then(|s| s.backend.clone())
            .or_else(|| Some(repo.spec.backend.kind_str().to_string())),
        mode: repo.spec.mode,
        server_configured: repo.spec.server.is_some(),
        suspended: repo.spec.suspend,
        snapshot_count: stats.and_then(|s| s.snapshot_count),
        total_size_bytes: stats.and_then(|s| s.total_size_bytes),
        index_blob_count: stats.and_then(|s| s.index_blob_count),
        last_observed_at: stats.and_then(|s| s.last_observed_at.clone()),
        server_endpoint: status
            .and_then(|s| s.server.as_ref())
            .and_then(|s| s.endpoint.clone()),
        admits: Some(admits(&repo.spec.allowed_namespaces)),
        failing_since: failing_since(conditions),
    };
    summary_from(&facts, &gate_hits(conditions, GateScope::covers_repository))
}

/// **Pure.** Which namespaces the spec admits — exact, unlike the status
/// count, whose `-1`/`0` sentinels are not counts.
fn admits(allowed: &AllowedNamespaces) -> AdmittedNamespacesView {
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

/// **Pure.** The policies whose repository set contains `key`.
///
/// The predicate itself is [`writes_into`], next to the policy views: it is the
/// same question that screen asks, and it was inlined here as a second copy.
fn policies_writing_into(policies: &[Arc<SnapshotPolicy>], key: &str) -> Vec<PolicyRef> {
    policies
        .iter()
        .filter(|p| writes_into(p, key))
        .map(|p| PolicyRef {
            namespace: p.metadata.namespace.clone().unwrap_or_default(),
            name: p.metadata.name.clone().unwrap_or_default(),
        })
        .collect()
}

/// **Pure.** The schedules that fire any of `writing`, as rows, sorted.
///
/// [`fires_policy`] is the schedule screen's own predicate (a `policyRef` by
/// name in the schedule's namespace, a `policySelector` with the operator's
/// matcher), so this lane can never disagree with what the operator fires.
fn schedules_firing(
    schedules: &[Arc<SnapshotSchedule>],
    writing: &[&Arc<SnapshotPolicy>],
) -> Vec<ScheduleRow> {
    let mut rows: Vec<ScheduleRow> = schedules
        .iter()
        .filter(|s| writing.iter().any(|p| fires_policy(s, p)))
        .map(|s| schedule_row(s))
        .collect();
    rows.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    rows
}

/// **Pure.** The replications that *read* from `key` — both kinds, since
/// a repository is equally drained by a snapshot copy and by a blob sync.
fn replications_from(
    snapshot: &[Arc<SnapshotReplication>],
    repository: &[Arc<RepositoryReplication>],
    key: &str,
) -> Vec<ReplicationRef> {
    let from_snapshot = snapshot.iter().filter_map(|r| {
        let owner_ns = r.metadata.namespace.clone().unwrap_or_default();
        (repo_key(&r.spec.source_ref, &owner_ns) == key).then(|| ReplicationRef {
            kind: ReplicationKind::SnapshotReplication,
            name: r.metadata.name.clone().unwrap_or_default(),
            namespace: owner_ns,
        })
    });
    let from_repository = repository.iter().filter_map(|r| {
        let owner_ns = r.metadata.namespace.clone().unwrap_or_default();
        (repo_key(&r.spec.source_ref, &owner_ns) == key).then(|| ReplicationRef {
            kind: ReplicationKind::RepositoryReplication,
            name: r.metadata.name.clone().unwrap_or_default(),
            namespace: owner_ns,
        })
    });
    from_snapshot.chain(from_repository).collect()
}

/// **Pure.** The replications that *write into* `key`.
///
/// Only `SnapshotReplication` can: a `RepositoryReplication` writes to a bare
/// backend, which is not a repository CR and therefore not something that can
/// name this one as a destination.
fn replications_into(snapshot: &[Arc<SnapshotReplication>], key: &str) -> Vec<ReplicationRef> {
    snapshot
        .iter()
        .filter_map(|r| {
            let owner_ns = r.metadata.namespace.clone().unwrap_or_default();
            (repo_key(&r.spec.destination_ref, &owner_ns) == key).then(|| ReplicationRef {
                kind: ReplicationKind::SnapshotReplication,
                name: r.metadata.name.clone().unwrap_or_default(),
                namespace: owner_ns,
            })
        })
        .collect()
}

/// **Pure.** The `Maintenance` governing this repository, managed or foreign.
///
/// The namespace guard lives in [`covering_maintenances`], shared with the fleet
/// graph — which did not have it, and coloured a repository degraded because a
/// same-named one in another namespace had a failing compaction.
fn covering_maintenance(
    maintenances: &[Arc<Maintenance>],
    kind: RepositoryKind,
    name: &str,
    namespace: Option<&str>,
) -> Option<Arc<Maintenance>> {
    covering_maintenances(maintenances, kind, name, namespace)
        .next()
        .cloned()
}

/// **Pure.** A found session Job as the SPA's session record.
///
/// `pod` is left unset: naming it needs a `pods` LIST the read API does not
/// perform, and the browse endpoints (which do exec into the pod) resolve it
/// themselves. `reused` is always true — a session the detail screen *finds* is
/// by definition one that already existed.
fn session_info(job: &Job, limits: WireLimits) -> SessionInfo {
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

/// `GET /api/v1/repositories?namespace=`
async fn list(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<Vec<RepositorySummary>>, ApiError> {
    let namespace = q.namespace.as_deref();
    let client = client_for(&app, &id)?;
    let repositories = app
        .source
        .list::<Repository>(&id, &client, namespace)
        .await?;
    let cluster = app
        .source
        .list::<ClusterRepository>(&id, &client, None)
        .await?;

    let mut rows: Vec<RepositorySummary> = repositories
        .iter()
        .map(|r| view_repository(r))
        .chain(cluster.iter().map(|r| view_cluster_repository(r)))
        .collect();
    // Stable, kind-then-namespace-then-name: the table must not reshuffle
    // between polls just because a watch delivered objects in a new order.
    rows.sort_by(|a, b| (&a.kind, &a.namespace, &a.name).cmp(&(&b.kind, &b.namespace, &b.name)));
    Ok(Json(rows))
}

/// `GET /api/v1/repositories/{kind}/{name}?namespace=`
async fn detail(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((kind, name)): UiPath<(RepositoryKindPath, String)>,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<RepositoryDetail>, ApiError> {
    let client = client_for(&app, &id)?;
    let namespace = q.namespace.as_deref();

    let (summary, key, identity_cluster, catalog, health, server, seed, conditions, repo_ns) =
        match kind {
            RepositoryKindPath::Repository => {
                let ns = namespace.ok_or_else(missing_namespace)?;
                let repo = app
                    .source
                    .get::<Repository>(&id, &client, Some(ns), &name)
                    .await?
                    .ok_or_else(|| not_found("Repository", Some(ns), &name))?;
                let status = repo.status.clone();
                (
                    view_repository(&repo),
                    format!("Repository/{ns}/{name}"),
                    repo.spec
                        .identity_defaults
                        .as_ref()
                        .and_then(|d| d.cluster.clone()),
                    status
                        .as_ref()
                        .and_then(|s| s.catalog.as_ref())
                        .map(catalog_view),
                    status
                        .as_ref()
                        .and_then(|s| s.health.as_ref())
                        .map(health_view),
                    status
                        .as_ref()
                        .and_then(|s| s.server.as_ref())
                        .map(server_view),
                    status.as_ref().and_then(|s| s.seed.as_ref()).map(seed_view),
                    status.map(|s| s.conditions).unwrap_or_default(),
                    Some(ns.to_string()),
                )
            }
            RepositoryKindPath::ClusterRepository => {
                let repo = app
                    .source
                    .get::<ClusterRepository>(&id, &client, None, &name)
                    .await?
                    .ok_or_else(|| not_found("ClusterRepository", None, &name))?;
                let status = repo.status.clone();
                (
                    view_cluster_repository(&repo),
                    format!("ClusterRepository/{name}"),
                    repo.spec
                        .identity_defaults
                        .as_ref()
                        .and_then(|d| d.cluster.clone()),
                    status
                        .as_ref()
                        .and_then(|s| s.catalog.as_ref())
                        .map(catalog_view),
                    status
                        .as_ref()
                        .and_then(|s| s.health.as_ref())
                        .map(health_view),
                    status
                        .as_ref()
                        .and_then(|s| s.server.as_ref())
                        .map(server_view),
                    status.as_ref().and_then(|s| s.seed.as_ref()).map(seed_view),
                    status.map(|s| s.conditions).unwrap_or_default(),
                    None,
                )
            }
        };

    // The referents are read cluster-wide: a policy in another namespace can
    // legitimately write into a `ClusterRepository`, and a caller who may not
    // see it simply gets a shorter list rather than an error.
    let policies = app
        .source
        .list::<SnapshotPolicy>(&id, &client, None)
        .await?;
    let snapshot_replications = app
        .source
        .list::<SnapshotReplication>(&id, &client, None)
        .await?;
    let repository_replications = app
        .source
        .list::<RepositoryReplication>(&id, &client, None)
        .await?;
    let maintenances = app.source.list::<Maintenance>(&id, &client, None).await?;
    let schedules = app
        .source
        .list::<SnapshotSchedule>(&id, &client, None)
        .await?;

    let sessions = load_sessions(&app, client, kind.kind(), repo_ns.as_deref(), &name).await?;

    Ok(Json(view_detail(
        summary,
        &key,
        kind.kind(),
        identity_cluster,
        catalog,
        health,
        server,
        seed,
        &conditions,
        &policies,
        &snapshot_replications,
        &repository_replications,
        &maintenances,
        &schedules,
        sessions,
    )))
}

/// Look for a warm browse session against this repository, under the caller's
/// own client — a session Job is an ordinary `Job` the caller either may read or
/// may not.
///
/// A `ClusterRepository`'s session lives in the operator's namespace; a
/// namespaced repository's in its own. With no operator namespace configured
/// there is nowhere to look, and reporting "no sessions" is the honest answer.
async fn load_sessions(
    app: &AppState,
    client: kube::Client,
    kind: RepositoryKind,
    repo_namespace: Option<&str>,
    name: &str,
) -> Result<Vec<SessionInfo>, ApiError> {
    let job_namespace = match kind {
        RepositoryKind::Repository => repo_namespace.map(str::to_string),
        RepositoryKind::ClusterRepository => app.cfg.operator_namespace.clone(),
    };
    let Some(job_namespace) = job_namespace else {
        return Ok(Vec::new());
    };
    let ctx = ops_ctx(&app.cfg, client, Some(&job_namespace));
    let found = kopiur_ops::browse::session::find_session_job(
        &ctx,
        &job_namespace,
        kind,
        repo_namespace,
        name,
    )
    .await?;
    let limits = WireLimits::from_config(&app.cfg);
    Ok(found.iter().map(|job| session_info(job, limits)).collect())
}

/// **Pure.** `Repository.status.catalog` as the wire view.
fn catalog_view(c: &kopiur_api::repository::CatalogStatus) -> CatalogView {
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
fn health_view(h: &kopiur_api::repository::RepositoryHealthStatus) -> HealthProbeView {
    HealthProbeView {
        last_probe_at: h.last_probe_at.clone(),
        last_healthy_at: h.last_healthy_at.clone(),
        consecutive_probe_failures: h.consecutive_probe_failures,
    }
}

/// **Pure.** `Repository.status.server` as the wire view. The generated Secret
/// reference is deliberately dropped: the UI never names a credential.
fn server_view(s: &kopiur_api::server::ServerStatus) -> ServerView {
    ServerView {
        endpoint: s.endpoint.clone(),
        read_only: s.read_only,
        auth_mode: s.auth_mode.clone(),
    }
}

/// **Pure.** `Repository.status.seed` as the wire view.
fn seed_view(s: &kopiur_api::seed::SeedStatus) -> SeedView {
    SeedView {
        mode: s.mode.as_ref().map(|m| format!("{m:?}")),
        source: s.source.clone(),
        seeded_at: s.seeded_at.clone(),
        snapshots_copied: s.snapshot_count,
    }
}

/// The 400 a namespaced repository lookup answers when the caller named no
/// namespace.
fn missing_namespace() -> ApiError {
    problem(
        400,
        "namespace-required",
        "A Repository lookup needs the namespace it lives in.",
        "Two namespaces may each hold a Repository with this name.",
        "add ?namespace=<namespace> to the request, or ask for a cluster-repository instead",
    )
}

/// The 404 for a repository that is not there.
fn not_found(kind: &str, namespace: Option<&str>, name: &str) -> ApiError {
    let scope = kopiur_ops::scope_suffix(namespace);
    problem(
        404,
        "not-found",
        format!("There is no {kind} called {name}{scope}."),
        "It was deleted, renamed, or never existed.",
        "reload the repositories list",
    )
}

#[cfg(test)]
mod tests;
