//! `GET /api/v1/graph` — the repository topology: repositories, the policies and
//! namespaces feeding them, and the replication edges between them.
//!
//! # Node ids are repository keys
//!
//! Every repository node's id is [`kopiur_api::common::repo_key`] of the object
//! it stands for, so an edge built from a `RepositoryRef` lands on the right
//! node without a lookup table — and a ref that resolves to no object is
//! detected by exactly the same string comparison. Those refs are not dropped.
//! One that points where the caller's lists reached is dangling and becomes a
//! ghost node at [`Health::Failed`], because a policy pointed at a repository
//! that does not exist is the failure most worth drawing. One that points
//! outside them (another namespace under `?namespace=`, or a kind the caller may
//! not list) becomes a [`NodePresence::NotVisible`] node, which claims nothing.
//!
//! # Why the builder is pure
//!
//! [`build`] takes the objects and a clock and returns the whole graph. Every
//! interesting property — which nodes exist, which edges join them, what colour
//! each is — is therefore a table test over YAML fixtures rather than something
//! only a live cluster can show.
//!
//! [`Health::Failed`]: kopiur_ui_model::graph::Health::Failed
//! [`NodePresence::NotVisible`]: kopiur_ui_model::graph::NodePresence::NotVisible

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use chrono::{DateTime, Utc};

use kopiur_api::common::RepositoryRef;
use kopiur_api::repository::AnyRepository;
use kopiur_api::seed::seed_repository_ref;
use kopiur_api::{
    ClusterRepository, Maintenance, Repository, RepositoryReplication, SnapshotPolicy,
    SnapshotReplication,
};
use kopiur_ui_model::graph::{GraphEdge, GraphNode, RepositoryGraph};

use crate::AppState;
use crate::api::problem::ApiError;
use crate::api::repository_refs::{
    ListedRepositories, listed_or_refused, policy_references, referenced_namespaces,
};
use crate::api::{NamespaceQuery, UiQuery, client_for};
use crate::auth::CurrentIdentity;

mod edges;
mod health;
mod nodes;

use edges::{
    allowed_namespace_edges, policy_membership_edges, repository_replication_edge, seed_edge,
    snapshot_replication_edge,
};
pub use health::{
    has_error_gate, policy_health, repository_health, repository_replication_health,
    snapshot_replication_health,
};
use nodes::{any_repositories, policy_node, repository_node};

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/graph", get(handler))
}

/// Everything [`build`] draws from, gathered by [`load`].
///
/// Borrowed slices of `Arc`s because that is what [`crate::cache::Source`]
/// returns in both of its arms — the cache hands out shared objects and the
/// impersonated path wraps its own, so a builder over `&[Arc<K>]` never forces a
/// clone of the fleet.
pub struct GraphInputs<'a> {
    /// Namespaced repositories in scope.
    pub repositories: &'a [Arc<Repository>],
    /// Cluster repositories (always cluster-wide).
    pub cluster_repositories: &'a [Arc<ClusterRepository>],
    /// Policies whose repository refs become membership edges.
    pub policies: &'a [Arc<SnapshotPolicy>],
    /// Snapshot replications: repository-to-repository copy edges.
    pub snapshot_replications: &'a [Arc<SnapshotReplication>],
    /// Repository replications: repository-to-backend copy edges.
    pub repository_replications: &'a [Arc<RepositoryReplication>],
    /// Maintenance resources, which can degrade an otherwise healthy repository.
    pub maintenances: &'a [Arc<Maintenance>],
    /// Which repositories were listed and how far those lists reached, so a
    /// reference to one that is not here can be told apart from a dangling one.
    pub listed: &'a ListedRepositories,
    /// The server's clock, stamped on the graph so the SPA can age it.
    pub now: DateTime<Utc>,
}

/// **Pure.** Assemble the whole topology.
///
/// Nodes are emitted before edges so every edge can be checked against the node
/// set; an edge endpoint that is still missing at that point mints a ghost node
/// rather than being silently dropped.
pub fn build(inputs: &GraphInputs) -> RepositoryGraph {
    let mut nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
    let mut edges: Vec<GraphEdge> = Vec::new();

    for repo in any_repositories(inputs) {
        let node = repository_node(repo, inputs.maintenances);
        nodes.insert(node.id.clone(), node);
    }
    for policy in inputs.policies {
        let node = policy_node(policy, inputs.listed);
        nodes.insert(node.id.clone(), node);
    }

    for repo in inputs.cluster_repositories {
        allowed_namespace_edges(repo, &mut nodes, &mut edges);
    }
    for policy in inputs.policies {
        policy_membership_edges(policy, inputs.listed, &mut nodes, &mut edges);
    }
    for repo in any_repositories(inputs) {
        seed_edge(
            repo.spec_seed().and_then(seed_repository_ref),
            repo.namespace().unwrap_or_default(),
            &repo.key(),
            repo.seed().is_some_and(|s| s.seeded_at.is_some()),
            inputs.listed,
            &mut nodes,
            &mut edges,
        );
    }
    for repl in inputs.snapshot_replications {
        snapshot_replication_edge(repl, inputs.listed, &mut nodes, &mut edges);
    }
    for repl in inputs.repository_replications {
        repository_replication_edge(repl, inputs.listed, &mut nodes, &mut edges);
    }

    RepositoryGraph {
        nodes: nodes.into_values().collect(),
        edges,
        generated_at: inputs.now.to_rfc3339(),
    }
}

/// Read every object the graph is built from, under the caller's identity.
async fn load(
    app: &AppState,
    id: &crate::auth::identity::Identity,
    namespace: Option<&str>,
) -> Result<RepositoryGraph, ApiError> {
    let client = client_for(app, id)?;
    // A caller who may not list one of the repository kinds still gets the graph
    // of what they may see, with the rest drawn as not visible.
    let repositories =
        listed_or_refused(app.source.list::<Repository>(id, &client, namespace).await)?;
    let cluster_repositories = listed_or_refused(
        app.source
            .list::<ClusterRepository>(id, &client, None)
            .await,
    )?;
    let policies = app
        .source
        .list::<SnapshotPolicy>(id, &client, namespace)
        .await?;
    let snapshot_replications = app
        .source
        .list::<SnapshotReplication>(id, &client, namespace)
        .await?;
    let repository_replications = app
        .source
        .list::<RepositoryReplication>(id, &client, namespace)
        .await?;
    let maintenances = app
        .source
        .list::<Maintenance>(id, &client, namespace)
        .await?;
    let cluster_lists = cluster_repositories.as_deref().unwrap_or_default();
    let repository_lists = repositories.as_deref().unwrap_or_default();
    let listed = ListedRepositories::covering(
        &app.source,
        id,
        &client,
        namespace,
        repositories.as_deref(),
        cluster_repositories.as_deref(),
        &referenced_namespaces(
            policy_references(&policies)
                .chain(replication_references(
                    &snapshot_replications,
                    &repository_replications,
                ))
                .chain(seed_references(repository_lists, cluster_lists)),
        ),
    )
    .await?;

    Ok(build(&GraphInputs {
        repositories: repository_lists,
        cluster_repositories: cluster_lists,
        policies: &policies,
        snapshot_replications: &snapshot_replications,
        repository_replications: &repository_replications,
        maintenances: &maintenances,
        listed: &listed,
        now: Utc::now(),
    }))
}

/// **Pure.** The repositories the replications copy from and into.
fn replication_references<'a>(
    snapshot: &'a [Arc<SnapshotReplication>],
    repository: &'a [Arc<RepositoryReplication>],
) -> impl Iterator<Item = (&'a RepositoryRef, &'a str)> {
    let snapshot = snapshot.iter().flat_map(|r| {
        let owner_ns = r.metadata.namespace.as_deref().unwrap_or_default();
        [&r.spec.source_ref, &r.spec.destination_ref].map(|rref| (rref, owner_ns))
    });
    snapshot.chain(repository.iter().map(|r| {
        let owner_ns = r.metadata.namespace.as_deref().unwrap_or_default();
        (&r.spec.source_ref, owner_ns)
    }))
}

/// **Pure.** The repositories others were seeded from. A `ClusterRepository`
/// has no namespace to resolve against, so its reference names one itself.
fn seed_references<'a>(
    repositories: &'a [Arc<Repository>],
    cluster_repositories: &'a [Arc<ClusterRepository>],
) -> impl Iterator<Item = (&'a RepositoryRef, &'a str)> {
    let namespaced = repositories.iter().map(|r| AnyRepository::from(&**r));
    let cluster = cluster_repositories
        .iter()
        .map(|r| AnyRepository::from(&**r));
    namespaced.chain(cluster).filter_map(|r| {
        let source = r.spec_seed().and_then(seed_repository_ref)?;
        Some((source, r.namespace().unwrap_or_default()))
    })
}

/// `GET /api/v1/graph`
async fn handler(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<RepositoryGraph>, ApiError> {
    Ok(Json(load(&app, &id, q.namespace.as_deref()).await?))
}

#[cfg(test)]
mod tests;
