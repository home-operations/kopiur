//! Graph shape: which nodes and edges the objects produce, ghosts, flags and selector labels.

use super::*;

#[test]
fn the_node_set_is_exactly_the_objects_plus_their_synthetic_peers() {
    let graph = built();
    let mut ids: Vec<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![
            "Backend/media/blobsync",
            "ClusterRepository/shared-all",
            "ClusterRepository/shared-list",
            "ClusterRepository/shared-selector",
            "Namespace/prod",
            "Namespace/staging",
            "NamespaceSelector/shared-selector",
            "Policy/media/nightly",
            "Policy/media/orphaned",
            "Repository/media/gone",
            "Repository/media/mirror",
            "Repository/media/nas",
        ]
    );
}

#[test]
fn the_edge_set_joins_them_as_the_objects_declare() {
    let graph = built();
    let mut ids: Vec<&str> = graph.edges.iter().map(|e| e.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![
            "AllowedNamespace/ClusterRepository/shared-list/Namespace/prod",
            "AllowedNamespace/ClusterRepository/shared-list/Namespace/staging",
            "AllowedNamespace/ClusterRepository/shared-selector/NamespaceSelector/shared-selector",
            "PolicyMembership/Policy/media/nightly/ClusterRepository/shared-list",
            "PolicyMembership/Policy/media/nightly/Repository/media/nas",
            "PolicyMembership/Policy/media/orphaned/Repository/media/gone",
            "RepositoryReplication/media/blobsync",
            "Seed/Repository/media/nas/Repository/media/mirror",
            "SnapshotReplication/media/offsite",
        ]
    );
}

#[test]
fn an_all_namespaces_cluster_repository_draws_a_flag_not_an_edge() {
    let graph = built();
    let all = graph
        .nodes
        .iter()
        .find(|n| n.id == "ClusterRepository/shared-all")
        .expect("the all-namespaces repository is a node");
    assert!(all.allows_all_namespaces);
    assert!(
        !graph.edges.iter().any(|e| e.from == all.id),
        "an edge to every namespace in the cluster is not a picture"
    );
    let listed = graph
        .nodes
        .iter()
        .find(|n| n.id == "ClusterRepository/shared-list")
        .unwrap();
    assert!(!listed.allows_all_namespaces);
}

#[test]
fn a_dangling_repository_reference_becomes_a_failed_ghost() {
    let graph = built();
    let ghost = graph
        .nodes
        .iter()
        .find(|n| n.id == "Repository/media/gone")
        .expect("a policy pointing at nothing still draws the nothing");
    assert!(ghost.missing);
    assert_eq!(ghost.presence, NodePresence::Missing);
    assert_eq!(ghost.health, Health::Failed);
    assert_eq!(ghost.kind, NodeKind::Repository);

    let policy = graph
        .nodes
        .iter()
        .find(|n| n.id == "Policy/media/orphaned")
        .unwrap();
    assert_eq!(
        policy.health,
        Health::Failed,
        "a policy that can back up nowhere is not healthy"
    );

    let edge = graph
        .edges
        .iter()
        .find(|e| e.to == "Repository/media/gone")
        .unwrap();
    assert_eq!(
        edge.health,
        Health::Failed,
        "an edge into a ghost is failed however healthy its source is"
    );
}

#[test]
fn a_namespace_selector_renders_the_selector_it_stands_for() {
    let graph = built();
    let selector = graph
        .nodes
        .iter()
        .find(|n| n.id == "NamespaceSelector/shared-selector")
        .unwrap();
    assert_eq!(selector.kind, NodeKind::NamespaceSelector);
    assert_eq!(selector.label, "backup=yes");
}

#[test]
fn the_graph_is_stamped_with_the_clock_it_was_built_at() {
    let graph = built();
    assert!(
        graph.generated_at.starts_with("2026-09-08T12:00:00"),
        "got {}",
        graph.generated_at
    );
}

/// `?namespace=media`, or a caller who may not list ClusterRepositories: a
/// reference out of what was listed proves nothing, so it is not drawn as a
/// missing, failed repository.
#[test]
fn a_reference_outside_what_was_listed_is_not_visible_rather_than_missing() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repositories:
    - { kind: Repository, name: nas, namespace: infra }
    - { kind: ClusterRepository, name: shared }
    - { kind: Repository, name: gone }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let narrow = listed(&[], only("media"), only("media"));
    let graph = build(&GraphInputs {
        repositories: &[],
        cluster_repositories: &[],
        policies: &[Arc::new(policy)],
        snapshot_replications: &[],
        repository_replications: &[],
        maintenances: &[],
        listed: &narrow,
        now: Utc::now(),
    });
    for (id, presence, health, label) in [
        (
            "Repository/infra/nas",
            NodePresence::NotVisible,
            Health::Unknown,
            "nas (not visible)",
        ),
        (
            "ClusterRepository/shared",
            NodePresence::NotVisible,
            Health::Unknown,
            "shared (not visible)",
        ),
        (
            "Repository/media/gone",
            NodePresence::Missing,
            Health::Failed,
            "gone (missing)",
        ),
    ] {
        let node = graph.nodes.iter().find(|n| n.id == id).unwrap();
        assert_eq!(node.presence, presence, "{id}");
        assert_eq!(node.missing, presence == NodePresence::Missing, "{id}");
        assert_eq!(node.health, health, "{id}");
        assert_eq!(node.label, label);
        let edge = graph.edges.iter().find(|e| e.to == id).unwrap();
        assert_eq!(edge.health, health, "{id}");
    }
}
