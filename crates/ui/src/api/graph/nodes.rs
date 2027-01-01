//! Building the graph's nodes: repositories, their backends, policies, and the
//! ghost a dangling reference becomes.

use std::collections::BTreeMap;
use std::sync::Arc;

use kopiur_api::backend::DirectBackend;
use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::{RepositoryKind, RepositoryRef, repo_key};
use kopiur_api::gates::GateScope;
use kopiur_api::repository::AnyRepository;
use kopiur_api::{Maintenance, RepositoryReplication, SnapshotPolicy};
use kopiur_ui_model::graph::{GraphNode, Health, NodeKind, NodePresence};

use crate::api::gate_hits;
use crate::api::repository_refs::{ListedRepositories, RefPresence};

use super::health::{maintenance_failing, policy_health, with_maintenance};
use super::{GraphInputs, repository_health};

/// Every repository of either kind, namespaced first. A node's id is the
/// repository's [`AnyRepository::key`] — its [`repo_key`].
pub(super) fn any_repositories<'a>(
    inputs: &GraphInputs<'a>,
) -> impl Iterator<Item = AnyRepository<'a>> {
    let repos = inputs
        .repositories
        .iter()
        .map(|r| AnyRepository::from(&**r));
    let cluster = inputs
        .cluster_repositories
        .iter()
        .map(|r| AnyRepository::from(&**r));
    repos.chain(cluster)
}

/// The node id of a policy.
pub(super) fn policy_id(policy: &SnapshotPolicy) -> String {
    format!(
        "Policy/{}/{}",
        policy.metadata.namespace.as_deref().unwrap_or_default(),
        policy.metadata.name.as_deref().unwrap_or_default()
    )
}

/// The graph node for one repository of either kind.
pub(super) fn repository_node(
    repo: AnyRepository<'_>,
    maintenances: &[Arc<Maintenance>],
) -> GraphNode {
    let name = repo.name().to_string();
    let namespace = repo.namespace();
    let gates = gate_hits(repo.conditions(), GateScope::covers_repository);
    let health = with_maintenance(
        repository_health(repo.phase(), repo.suspend(), &gates),
        // A cluster repository has no namespace of its own, and its
        // `Maintenance` is placed wherever the operator was told to put it.
        maintenance_failing(maintenances, repo.kind(), &name, namespace),
    );
    let (kind, label, allows_all_namespaces) = match repo {
        AnyRepository::Namespaced(_) => (
            NodeKind::Repository,
            format!("{}/{name}", namespace.unwrap_or_default()),
            false,
        ),
        AnyRepository::Cluster(c) => (
            NodeKind::ClusterRepository,
            name.clone(),
            allows_all(&c.spec.allowed_namespaces),
        ),
    };
    GraphNode {
        id: repo.key(),
        kind,
        label,
        name,
        namespace: namespace.map(str::to_string),
        health,
        presence: NodePresence::Present,
        missing: false,
        allows_all_namespaces,
        backend_kind: Some(repo.spec_backend().kind_str().to_string()),
        gates,
    }
}

/// Whether `spec.allowedNamespaces` admits every namespace. Exhaustive.
fn allows_all(allowed: &AllowedNamespaces) -> bool {
    match allowed {
        AllowedNamespaces::All(yes) => *yes,
        AllowedNamespaces::List(_) | AllowedNamespaces::Selector(_) => false,
    }
}

/// The graph node for one policy.
pub(super) fn policy_node(policy: &SnapshotPolicy, listed: &ListedRepositories) -> GraphNode {
    let name = policy.metadata.name.clone().unwrap_or_default();
    let namespace = policy.metadata.namespace.clone();
    let gates = gate_hits(
        policy
            .status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default(),
        GateScope::covers_snapshot_policy,
    );
    let health = policy_health(policy, listed);
    GraphNode {
        id: policy_id(policy),
        kind: NodeKind::Policy,
        label: format!("{}/{name}", namespace.as_deref().unwrap_or_default()),
        name,
        namespace,
        health,
        presence: NodePresence::Present,
        missing: false,
        allows_all_namespaces: false,
        backend_kind: None,
        gates,
    }
}

/// A node for a reference to a repository this graph has no object for.
///
/// `Missing` is `Failed` rather than `Unknown`: a reference to an object that is
/// not there will never reconcile, and drawing it grey would read as "not
/// observed yet". `NotVisible` is `Unknown`: all that is known is that this view
/// did not list it.
fn unlisted_node(id: &str, kind: NodeKind, presence: NodePresence) -> GraphNode {
    let (name, namespace) = match id.split('/').collect::<Vec<_>>().as_slice() {
        [_, ns, name] => ((*name).to_string(), Some((*ns).to_string())),
        [_, name] => ((*name).to_string(), None),
        _ => (id.to_string(), None),
    };
    let (health, why) = match presence {
        NodePresence::Missing => (Health::Failed, " (missing)"),
        NodePresence::NotVisible => (Health::Unknown, " (not visible)"),
        NodePresence::Present => (Health::Unknown, ""),
    };
    GraphNode {
        id: id.to_string(),
        kind,
        label: format!("{name}{why}"),
        name,
        namespace,
        health,
        presence,
        missing: presence == NodePresence::Missing,
        allows_all_namespaces: false,
        backend_kind: None,
        gates: Vec::new(),
    }
}

/// Resolve a repository ref to a node id, minting an [`unlisted_node`] when
/// nothing in the graph answers to it.
pub(super) fn resolve_repository(
    r: &RepositoryRef,
    owner_ns: &str,
    listed: &ListedRepositories,
    nodes: &mut BTreeMap<String, GraphNode>,
) -> String {
    let id = repo_key(r, owner_ns);
    if !nodes.contains_key(&id) {
        let kind = match r.kind {
            RepositoryKind::Repository => NodeKind::Repository,
            RepositoryKind::ClusterRepository => NodeKind::ClusterRepository,
        };
        let presence = match listed.presence(r, owner_ns) {
            RefPresence::Missing => NodePresence::Missing,
            // `Listed` and yet not a node: it exists, in a namespace this view
            // leaves out.
            RefPresence::Listed | RefPresence::NotVisible => NodePresence::NotVisible,
        };
        nodes.insert(id.clone(), unlisted_node(&id, kind, presence));
    }
    id
}

/// The non-secret location a backend points at, for a backend node's label.
///
/// Buckets, paths and hosts only — never a credential, never a `Secret`
/// reference. Exhaustive over [`DirectBackend`], so a new backend cannot ship
/// without someone deciding what of it is safe to draw.
pub(super) fn backend_location(backend: &DirectBackend) -> String {
    match backend {
        DirectBackend::S3(b) => format!("{}/{}", b.bucket, b.prefix.clone().unwrap_or_default()),
        DirectBackend::Azure(b) => {
            format!("{}/{}", b.container, b.prefix.clone().unwrap_or_default())
        }
        DirectBackend::Gcs(b) => format!("{}/{}", b.bucket, b.prefix.clone().unwrap_or_default()),
        DirectBackend::B2(b) => format!("{}/{}", b.bucket, b.prefix.clone().unwrap_or_default()),
        DirectBackend::Filesystem(b) => b.path.clone(),
        DirectBackend::Sftp(b) => format!("{}:{}", b.host, b.path),
        DirectBackend::WebDav(b) => b.url.clone(),
        DirectBackend::Rclone(b) => b.remote_path.clone(),
        DirectBackend::Gdrive(b) => b.folder_id.clone(),
    }
}

/// The `Backend/<repl-ns>/<repl-name>` node a repository replication writes to.
///
/// Keyed by the replication rather than by the backend's own coordinates because
/// a bare destination backend is not an object with an identity — two
/// replications naming the same bucket are two declarations, and collapsing them
/// into one node would claim a relationship the cluster does not record.
pub(super) fn backend_node(repl: &RepositoryReplication) -> GraphNode {
    let name = repl.metadata.name.clone().unwrap_or_default();
    let namespace = repl.metadata.namespace.clone().unwrap_or_default();
    let kind = repl.spec.destination.kind_str().to_string();
    let location = backend_location(&repl.spec.destination);
    GraphNode {
        id: format!("Backend/{namespace}/{name}"),
        kind: NodeKind::Backend,
        label: if location.is_empty() {
            kind.clone()
        } else {
            format!("{kind} {location}")
        },
        name,
        namespace: Some(namespace),
        health: Health::Unknown,
        presence: NodePresence::Present,
        missing: false,
        allows_all_namespaces: false,
        backend_kind: Some(kind),
        gates: Vec::new(),
    }
}
