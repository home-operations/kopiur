//! Building the graph's edges: namespace admission, policy membership, seeds
//! and both kinds of replication.

use std::collections::BTreeMap;

use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::RepositoryRef;
use kopiur_api::expand::label_selector_string;
use kopiur_api::repository::AnyRepository;
use kopiur_api::snapshot_policy::repository_refs;
use kopiur_api::{ClusterRepository, RepositoryReplication, SnapshotPolicy, SnapshotReplication};
use kopiur_ui_model::graph::{EdgeKind, GraphEdge, GraphNode, Health, NodeKind, NodePresence};

use crate::api::repository_refs::ListedRepositories;

use super::health::{edge_health_for, repository_replication_health, snapshot_replication_health};
use super::nodes::{backend_node, policy_id, resolve_repository};

/// The `AllowedNamespace` edges out of a cluster repository.
///
/// A `List` fans out to one `Namespace/<name>` node each; a `Selector` gets one
/// `NamespaceSelector/<cr-name>` node standing for whatever it matches (the UI
/// does not list namespaces, so enumerating them would be a second read the
/// caller may not even be allowed to make); `All` draws no edge at all, because
/// `allows_all_namespaces` on the node already says it and an edge to every
/// namespace in the cluster is not a picture. Exhaustive.
pub(super) fn allowed_namespace_edges(
    repo: &ClusterRepository,
    nodes: &mut BTreeMap<String, GraphNode>,
    edges: &mut Vec<GraphEdge>,
) {
    let from = AnyRepository::from(repo).key();
    let cr_name = repo.metadata.name.clone().unwrap_or_default();
    match &repo.spec.allowed_namespaces {
        AllowedNamespaces::List(names) => {
            for ns in names {
                let id = format!("Namespace/{ns}");
                nodes.entry(id.clone()).or_insert_with(|| GraphNode {
                    id: id.clone(),
                    kind: NodeKind::Namespace,
                    name: ns.clone(),
                    namespace: None,
                    label: ns.clone(),
                    health: Health::Healthy,
                    presence: NodePresence::Present,
                    missing: false,
                    allows_all_namespaces: false,
                    backend_kind: None,
                    gates: Vec::new(),
                });
                edges.push(GraphEdge {
                    id: format!("AllowedNamespace/{from}/{id}"),
                    from: from.clone(),
                    to: id,
                    kind: EdgeKind::AllowedNamespace,
                    label: None,
                    health: Health::Healthy,
                });
            }
        }
        AllowedNamespaces::Selector(sel) => {
            let id = format!("NamespaceSelector/{cr_name}");
            let rendered = label_selector_string(sel);
            nodes.entry(id.clone()).or_insert_with(|| GraphNode {
                id: id.clone(),
                kind: NodeKind::NamespaceSelector,
                name: cr_name.clone(),
                namespace: None,
                label: rendered.clone(),
                health: Health::Healthy,
                presence: NodePresence::Present,
                missing: false,
                allows_all_namespaces: false,
                backend_kind: None,
                gates: Vec::new(),
            });
            edges.push(GraphEdge {
                id: format!("AllowedNamespace/{from}/{id}"),
                from: from.clone(),
                to: id,
                kind: EdgeKind::AllowedNamespace,
                label: Some(rendered),
                health: Health::Healthy,
            });
        }
        AllowedNamespaces::All(_) => {}
    }
}

/// One `PolicyMembership` edge per repository a policy names.
pub(super) fn policy_membership_edges(
    policy: &SnapshotPolicy,
    listed: &ListedRepositories,
    nodes: &mut BTreeMap<String, GraphNode>,
    edges: &mut Vec<GraphEdge>,
) {
    let from = policy_id(policy);
    let owner_ns = policy.metadata.namespace.clone().unwrap_or_default();
    for r in repository_refs(&policy.spec) {
        let to = resolve_repository(r, &owner_ns, listed, nodes);
        let health = edge_health_for(nodes, &to, Health::Healthy);
        edges.push(GraphEdge {
            id: format!("PolicyMembership/{from}/{to}"),
            from: from.clone(),
            to,
            kind: EdgeKind::PolicyMembership,
            label: None,
            health,
        });
    }
}

/// A `Seed` edge from the repository this one was bootstrapped from.
///
/// Only migrate-mode seeds draw one: a blob-mode seed reads a bare backend,
/// which is not a node in this graph.
pub(super) fn seed_edge(
    source: Option<&RepositoryRef>,
    owner_ns: &str,
    to: &str,
    seeded: bool,
    listed: &ListedRepositories,
    nodes: &mut BTreeMap<String, GraphNode>,
    edges: &mut Vec<GraphEdge>,
) {
    let Some(source) = source else { return };
    let from = resolve_repository(source, owner_ns, listed, nodes);
    let health = edge_health_for(
        nodes,
        &from,
        if seeded {
            Health::Healthy
        } else {
            Health::Pending
        },
    );
    edges.push(GraphEdge {
        id: format!("Seed/{from}/{to}"),
        from,
        to: to.to_string(),
        kind: EdgeKind::Seed,
        label: None,
        health,
    });
}

/// The repository-to-repository copy edge of one `SnapshotReplication`.
pub(super) fn snapshot_replication_edge(
    repl: &SnapshotReplication,
    listed: &ListedRepositories,
    nodes: &mut BTreeMap<String, GraphNode>,
    edges: &mut Vec<GraphEdge>,
) {
    let owner_ns = repl.metadata.namespace.clone().unwrap_or_default();
    let from = resolve_repository(&repl.spec.source_ref, &owner_ns, listed, nodes);
    let to = resolve_repository(&repl.spec.destination_ref, &owner_ns, listed, nodes);
    let health = snapshot_replication_health(repl);
    edges.push(GraphEdge {
        id: format!(
            "SnapshotReplication/{owner_ns}/{}",
            repl.metadata.name.as_deref().unwrap_or_default()
        ),
        from,
        to,
        kind: EdgeKind::SnapshotReplication,
        label: Some(repl.spec.schedule.cron.clone()),
        health,
    });
}

/// The repository-to-backend copy edge of one `RepositoryReplication`.
pub(super) fn repository_replication_edge(
    repl: &RepositoryReplication,
    listed: &ListedRepositories,
    nodes: &mut BTreeMap<String, GraphNode>,
    edges: &mut Vec<GraphEdge>,
) {
    let owner_ns = repl.metadata.namespace.clone().unwrap_or_default();
    let from = resolve_repository(&repl.spec.source_ref, &owner_ns, listed, nodes);
    let destination = backend_node(repl);
    let to = destination.id.clone();
    nodes.entry(to.clone()).or_insert(destination);
    let health = repository_replication_health(repl);
    edges.push(GraphEdge {
        id: format!(
            "RepositoryReplication/{owner_ns}/{}",
            repl.metadata.name.as_deref().unwrap_or_default()
        ),
        from,
        to,
        kind: EdgeKind::RepositoryReplication,
        label: Some(repl.spec.schedule.cron.clone()),
        health,
    });
}
