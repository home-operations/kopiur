use super::*;

fn ref_of(kind: RepositoryKind, name: &str, namespace: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.into(),
        namespace: namespace.map(str::to_string),
    }
}

#[test]
fn resolves_to_same_namespace_when_ref_omits_it() {
    // A Maintenance in `apps` referencing `{ kind: Repository, name: nas }`
    // (no namespace) points at Repository apps/nas.
    let r = ref_of(RepositoryKind::Repository, "nas", None);
    assert!(r.resolves_to("apps", RepositoryKind::Repository, "nas", Some("apps")));
    assert!(!r.resolves_to("apps", RepositoryKind::Repository, "nas", Some("other")));
}

#[test]
fn resolves_to_honors_explicit_cross_namespace_ref() {
    let r = ref_of(RepositoryKind::Repository, "nas", Some("backups"));
    // Owner namespace is irrelevant once the ref pins one.
    assert!(r.resolves_to("apps", RepositoryKind::Repository, "nas", Some("backups")));
    assert!(!r.resolves_to("apps", RepositoryKind::Repository, "nas", Some("apps")));
}

#[test]
fn resolves_to_name_mismatch_is_false() {
    let r = ref_of(RepositoryKind::Repository, "nas", None);
    assert!(!r.resolves_to("apps", RepositoryKind::Repository, "other", Some("apps")));
}

#[test]
fn resolves_to_kind_mismatch_is_false_even_with_same_name() {
    // A `Repository` ref must never satisfy a `ClusterRepository` target and
    // vice versa, even when the names collide.
    let r = ref_of(RepositoryKind::Repository, "shared", None);
    assert!(!r.resolves_to("apps", RepositoryKind::ClusterRepository, "shared", None));

    let cr = ref_of(RepositoryKind::ClusterRepository, "shared", None);
    assert!(!cr.resolves_to("apps", RepositoryKind::Repository, "shared", Some("apps")));
}

#[test]
fn resolves_to_cluster_repository_ignores_namespace() {
    let cr = ref_of(RepositoryKind::ClusterRepository, "hetzner", None);
    assert!(cr.resolves_to("apps", RepositoryKind::ClusterRepository, "hetzner", None));
    // Even a stray namespace on the ref (webhook normally forbids it) still
    // resolves cluster-scoped.
    let stray = ref_of(RepositoryKind::ClusterRepository, "hetzner", Some("oops"));
    assert!(stray.resolves_to("apps", RepositoryKind::ClusterRepository, "hetzner", None));
}
