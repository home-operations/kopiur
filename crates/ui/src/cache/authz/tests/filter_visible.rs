//! filter_visible: which objects a visibility lets through.

use super::*;

// --- filter_visible -----------------------------------------------------

#[test]
fn visibility_all_passes_everything_through() {
    let items = vec![
        snapshot_in(Some("prod")),
        snapshot_in(Some("staging")),
        snapshot_in(None),
    ];
    assert_eq!(filter_visible(items, &Visibility::All).len(), 3);
}

#[test]
fn namespaced_visibility_keeps_only_the_permitted_namespaces() {
    let items = vec![
        snapshot_in(Some("prod")),
        snapshot_in(Some("staging")),
        snapshot_in(Some("dev")),
    ];
    let vis = Visibility::Namespaces(["prod".to_owned(), "dev".to_owned()].into());

    let kept = filter_visible(items, &vis);
    let names: BTreeSet<String> = kept
        .iter()
        .filter_map(|s| s.metadata.namespace.clone())
        .collect();
    assert_eq!(names, ["prod".to_owned(), "dev".to_owned()].into());
}

#[test]
fn an_empty_namespace_set_withholds_everything() {
    let items = vec![snapshot_in(Some("prod")), snapshot_in(Some("dev"))];
    assert!(
        filter_visible(items, &Visibility::Namespaces(BTreeSet::new())).is_empty(),
        "a caller allowed nowhere sees nothing",
    );
}

/// The case a namespace-only filter gets wrong if it is not thought about:
/// a `ClusterRepository` has no `metadata.namespace`, so it must NOT fall
/// through a `Namespaces` filter. Permission to list Snapshots in `prod`
/// says nothing about cluster-scoped repositories.
#[test]
fn a_cluster_scoped_object_needs_cluster_wide_visibility() {
    let repo = cluster_repository();

    assert_eq!(
        filter_visible(
            vec![Arc::clone(&repo)],
            &Visibility::Namespaces(["prod".to_owned()].into())
        )
        .len(),
        0,
        "namespace-scoped permission must not leak a cluster-scoped object",
    );
    assert_eq!(
        filter_visible(vec![repo], &Visibility::All).len(),
        1,
        "cluster-wide permission does show cluster-scoped objects",
    );
}
