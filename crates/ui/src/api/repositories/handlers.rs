//! The list and detail route handlers, and the reads the detail view gathers.

use axum::Json;
use axum::extract::State;

use kopiur_api::common::RepositoryKind;
use kopiur_api::repository::AnyRepository;
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, SnapshotPolicy,
    SnapshotReplication, SnapshotSchedule,
};
use kopiur_ui_model::views::{
    CatalogView, HealthProbeView, RepositoryDetail, RepositorySummary, SeedView, ServerView,
    SessionInfo,
};

use crate::AppState;
use crate::api::problem::{ApiError, not_found, problem};
use crate::api::{NamespaceQuery, RepositoryKindPath, UiPath, UiQuery, client_for, ops_ctx};
use crate::auth::CurrentIdentity;
use crate::config::WireLimits;

use super::view::{catalog_view, health_view, seed_view, server_view, session_info};
use super::{view_any_repository, view_cluster_repository, view_detail, view_repository};

/// `GET /api/v1/repositories?namespace=`
pub(super) async fn list(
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
pub(super) async fn detail(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((kind, name)): UiPath<(RepositoryKindPath, String)>,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<RepositoryDetail>, ApiError> {
    let client = client_for(&app, &id)?;
    let namespace = q.namespace.as_deref();

    let parts = match kind {
        RepositoryKindPath::Repository => {
            let ns = namespace.ok_or_else(missing_namespace)?;
            let repo = app
                .source
                .get::<Repository>(&id, &client, Some(ns), &name)
                .await?
                .ok_or_else(|| not_found("Repository", Some(ns), &name, GONE, "repositories"))?;
            DetailParts::of(AnyRepository::from(&*repo))
        }
        RepositoryKindPath::ClusterRepository => {
            let repo = app
                .source
                .get::<ClusterRepository>(&id, &client, None, &name)
                .await?
                .ok_or_else(|| not_found("ClusterRepository", None, &name, GONE, "repositories"))?;
            DetailParts::of(AnyRepository::from(&*repo))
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

    let sessions =
        load_sessions(&app, client, kind.kind(), parts.repo_ns.as_deref(), &name).await?;

    Ok(Json(view_detail(
        parts.summary,
        &parts.key,
        kind.kind(),
        parts.identity_cluster,
        parts.catalog,
        parts.health,
        parts.server,
        parts.seed,
        &parts.conditions,
        &policies,
        &snapshot_replications,
        &repository_replications,
        &maintenances,
        &schedules,
        sessions,
    )))
}

/// The per-repository half of the detail screen, read off either kind.
struct DetailParts {
    summary: RepositorySummary,
    /// The repository's [`repo_key`](kopiur_api::common::repo_key).
    key: String,
    identity_cluster: Option<String>,
    catalog: Option<CatalogView>,
    health: Option<HealthProbeView>,
    server: Option<ServerView>,
    seed: Option<SeedView>,
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
    repo_ns: Option<String>,
}

impl DetailParts {
    /// **Pure.** Project one fetched repository.
    fn of(repo: AnyRepository<'_>) -> Self {
        Self {
            summary: view_any_repository(repo),
            key: repo.key(),
            identity_cluster: repo.identity_cluster().map(str::to_string),
            catalog: repo.catalog().map(catalog_view),
            health: repo.health().map(health_view),
            server: repo.server_status().map(server_view),
            seed: repo.seed().map(seed_view),
            conditions: repo.conditions().to_vec(),
            repo_ns: repo.namespace().map(str::to_string),
        }
    }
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

/// Why a repository the caller named is not there, for its 404.
pub(super) const GONE: &str = "It was deleted, renamed, or never existed.";
