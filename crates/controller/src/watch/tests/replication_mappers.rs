use super::*;

// --- destination TLS-CA ConfigMap -> RepositoryReplication ---------------

fn repl_with_dest_ca(name: &str, ns: &str, ca_configmap: Option<&str>) -> RepositoryReplication {
    use kopiur_api::common::{ConfigMapKeyRef, CronSpec, TlsConfig};
    use kopiur_api::repository_replication::RepositoryReplicationSpec;
    let mut r = RepositoryReplication::new(
        name,
        RepositoryReplicationSpec {
            source_ref: rref(RepositoryKind::Repository, "nas", None),
            destination: DirectBackend::S3(S3Backend {
                bucket: "mirror".into(),
                prefix: None,
                endpoint: Some("https://minio.internal".into()),
                region: None,
                auth: None,
                tls: ca_configmap.map(|cm| TlsConfig {
                    ca_bundle_ref: Some(ConfigMapKeyRef {
                        config_map_name: Some(cm.into()),
                        key: None,
                    }),
                    insecure_skip_verify: false,
                    disable_tls: false,
                }),
            }),
            schedule: CronSpec {
                cron: "0 3 * * *".into(),
                jitter: None,
                timezone: None,
            },
            mover: None,
            suspend: false,
            sync: None,
        },
    );
    r.metadata.namespace = Some(ns.into());
    r
}

fn cm_meta(name: &str, ns: &str) -> PartialObjectMeta<ConfigMap> {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": { "name": name, "namespace": ns },
    }))
    .expect("configmap meta fixture")
}

// --- SnapshotReplication mappers (issue #368) ----------------------------

fn srepl(name: &str, ns: &str, source: RepositoryRef, dest: RepositoryRef) -> SnapshotReplication {
    use kopiur_api::SnapshotReplicationSpec;
    use kopiur_api::common::CronSpec;
    let mut s = SnapshotReplication::new(
        name,
        SnapshotReplicationSpec {
            source_ref: source,
            destination_ref: dest,
            schedule: CronSpec {
                cron: "0 6 * * *".into(),
                jitter: None,
                timezone: None,
            },
            selection: None,
            migrate: None,
            pruning: None,
            mover: None,
            credential_projection: None,
            suspend: false,
        },
    );
    s.metadata.namespace = Some(ns.into());
    s
}

/// A minimal namespaced `Repository` fixture parsed the cluster's way
/// (`RepositorySpec` derives no `Default`, so a literal would need every field).
fn repo_fixture(name: &str, ns: &str, secret: &str) -> Repository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": secret } },
        }
    }))
    .expect("repository fixture")
}

/// A minimal `ClusterRepository` fixture (password Secret pinned to a namespace).
fn crepo_fixture(name: &str, secret: &str, secret_ns: &str) -> ClusterRepository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": secret, "namespace": secret_ns } },
            "allowedNamespaces": { "all": true },
        }
    }))
    .expect("cluster repository fixture")
}

/// Issue #677 recovery path: a `RepositoryReplication` admitted while its
/// source `ClusterRepository` did not exist parks on `MissingDependency`. The
/// repository's CREATION must re-enqueue exactly the replications sourcing
/// from it, so the replication proceeds at once instead of on a requeue.
#[test]
fn cluster_repository_creation_requeues_the_replications_sourcing_it() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let (reader, mut writer) = store::<RepositoryReplication>();
    let repl = |name: &str, kind: &str, source: &str| -> RepositoryReplication {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "RepositoryReplication",
            "metadata": { "name": name, "namespace": "kopiur-system" },
            "spec": {
                "sourceRef": { "kind": kind, "name": source },
                "destination": { "filesystem": { "path": "/mirror" } },
                "schedule": { "cron": "0 4 * * *" },
            }
        }))
        .expect("replication fixture")
    };
    for r in [
        repl("offsite", "ClusterRepository", "onsite"),
        repl("other-cluster", "ClusterRepository", "elsewhere"),
        // A namespaced Repository with the same NAME is not this repository.
        repl("same-name-ns", "Repository", "onsite"),
    ] {
        writer.apply_watcher_event(&Event::Apply(r));
    }
    let hits: Vec<String> = cluster_repository_to_replications(
        &reader,
        &crepo_fixture("onsite", "pw", "kopiur-system"),
    )
    .into_iter()
    .map(|r| r.name)
    .collect();
    assert_eq!(hits, vec!["offsite"]);
}

#[test]
fn snapshot_replication_repo_mapper_matches_source_or_destination() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let (reader, mut writer) = store::<SnapshotReplication>();
    for s in [
        // Source targets the changed repo (same-namespace default).
        srepl(
            "by-source",
            "backups",
            rref(RepositoryKind::Repository, "nas", None),
            rref(RepositoryKind::ClusterRepository, "offsite", None),
        ),
        // DESTINATION targets it (explicit cross-namespace ref).
        srepl(
            "by-dest",
            "media",
            rref(RepositoryKind::Repository, "other", None),
            rref(RepositoryKind::Repository, "nas", Some("backups")),
        ),
        // Neither endpoint targets it.
        srepl(
            "unrelated",
            "backups",
            rref(RepositoryKind::Repository, "other", None),
            rref(RepositoryKind::ClusterRepository, "offsite", None),
        ),
    ] {
        writer.apply_watcher_event(&Event::Apply(s));
    }
    let repo = repo_fixture("nas", "backups", "pw");

    let mut hits: Vec<String> = repository_to_snapshot_replications(&reader, &repo)
        .into_iter()
        .map(|r| r.name)
        .collect();
    hits.sort();
    assert_eq!(hits, vec!["by-dest", "by-source"]);

    // The ClusterRepository mapper matches only ClusterRepository refs.
    let crepo = crepo_fixture("offsite", "pw", "kopiur-system");
    let mut hits: Vec<String> = cluster_repository_to_snapshot_replications(&reader, &crepo)
        .into_iter()
        .map(|r| r.name)
        .collect();
    hits.sort();
    assert_eq!(hits, vec!["by-source", "unrelated"]);
}

/// Multi-repo fan-out (#368): a policy listing repositories A and B must be
/// requeued when EITHER changes — the any-of predicate over
/// `repository_refs`, exercised through the real mappers + store.
#[test]
fn multi_repo_policy_mapper_requeues_on_any_listed_repository() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let (reader, mut writer) = store::<SnapshotPolicy>();
    let multi: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "backups" },
        "spec": {
            "repositories": [
                { "kind": "Repository", "name": "nas-a" },
                { "kind": "ClusterRepository", "name": "offsite-b" },
            ],
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    }))
    .expect("multi-repo policy fixture");
    let single: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "solo", "namespace": "backups" },
        "spec": {
            "repository": { "kind": "Repository", "name": "other" },
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    }))
    .expect("single-repo policy fixture");
    writer.apply_watcher_event(&Event::Apply(multi));
    writer.apply_watcher_event(&Event::Apply(single));

    // Repo A (a member, namespaced) requeues the multi-repo policy.
    let hits = repository_to_policies(&reader, &repo_fixture("nas-a", "backups", "pw"));
    assert_eq!(
        hits.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        vec!["pg"]
    );
    // Repo B (a member, cluster-scoped) requeues the SAME policy: an
    // event on the SECOND listed repository must not be invisible.
    let hits = cluster_repository_to_policies(&reader, &crepo_fixture("offsite-b", "pw", "sys"));
    assert_eq!(
        hits.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        vec!["pg"]
    );
    // A member's name under the WRONG scope matches nothing: `nas-a` is a
    // namespaced member, not a cluster one.
    assert!(
        cluster_repository_to_policies(&reader, &crepo_fixture("nas-a", "pw", "sys")).is_empty()
    );
    // An unrelated repository requeues nothing from the multi set.
    assert!(
        repository_to_policies(&reader, &repo_fixture("unrelated", "backups", "pw")).is_empty()
    );
}

fn secret_meta(name: &str, ns: &str) -> PartialObjectMeta<Secret> {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": name, "namespace": ns },
    }))
    .expect("secret meta fixture")
}

#[test]
fn snapshot_replication_secret_mapper_joins_through_the_repository() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    // A Repository in `backups` whose password Secret is `nas-pw` (same ns).
    let (repo_reader, mut repo_writer) = store::<Repository>();
    repo_writer.apply_watcher_event(&Event::Apply(repo_fixture("nas", "backups", "nas-pw")));

    let (srepl_reader, mut srepl_writer) = store::<SnapshotReplication>();
    srepl_writer.apply_watcher_event(&Event::Apply(srepl(
        "offsite",
        "backups",
        rref(RepositoryKind::Repository, "nas", None),
        rref(RepositoryKind::ClusterRepository, "shared", None),
    )));
    srepl_writer.apply_watcher_event(&Event::Apply(srepl(
        "unrelated",
        "backups",
        rref(RepositoryKind::Repository, "other", None),
        rref(RepositoryKind::ClusterRepository, "shared", None),
    )));

    // The repo's Secret maps exactly the replication referencing that repo.
    let hits = secret_to_snapshot_replications(
        &srepl_reader,
        &repo_reader,
        &secret_meta("nas-pw", "backups"),
    );
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].name, "offsite");
    // Same name in another namespace, or an unrelated Secret: nothing.
    assert!(
        secret_to_snapshot_replications(
            &srepl_reader,
            &repo_reader,
            &secret_meta("nas-pw", "media")
        )
        .is_empty()
    );
    assert!(
        secret_to_snapshot_replications(
            &srepl_reader,
            &repo_reader,
            &secret_meta("nope", "backups")
        )
        .is_empty()
    );
}

#[test]
fn snapshot_replication_cluster_secret_mapper_joins_through_the_cluster_repo() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let (crepo_reader, mut crepo_writer) = store::<ClusterRepository>();
    crepo_writer.apply_watcher_event(&Event::Apply(crepo_fixture(
        "shared",
        "shared-pw",
        "kopiur-system",
    )));
    let (srepl_reader, mut srepl_writer) = store::<SnapshotReplication>();
    // The DESTINATION targets the ClusterRepository — a dest-side credential
    // fix must re-trigger too.
    srepl_writer.apply_watcher_event(&Event::Apply(srepl(
        "offsite",
        "backups",
        rref(RepositoryKind::Repository, "nas", None),
        rref(RepositoryKind::ClusterRepository, "shared", None),
    )));
    let hits = secret_to_snapshot_replications_via_cluster(
        &srepl_reader,
        &crepo_reader,
        &secret_meta("shared-pw", "kopiur-system"),
        None,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "offsite");
    assert!(
        secret_to_snapshot_replications_via_cluster(
            &srepl_reader,
            &crepo_reader,
            &secret_meta("shared-pw", "elsewhere"),
            None,
        )
        .is_empty(),
        "a ClusterRepository's Secret ref pins its namespace"
    );
}

#[test]
fn configmap_mapper_targets_replications_by_destination_name_and_own_namespace() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let (reader, mut writer) = store::<RepositoryReplication>();
    for repl in [
        // Destination references `internal-ca` in its own namespace `backups`.
        repl_with_dest_ca("offsite", "backups", Some("internal-ca")),
        // Same ConfigMap name, DIFFERENT namespace — must not map: the
        // destination bundle resolves in the CR's own namespace.
        repl_with_dest_ca("other-ns", "media", Some("internal-ca")),
        // No caBundleRef at all — never maps.
        repl_with_dest_ca("plain", "backups", None),
    ] {
        writer.apply_watcher_event(&Event::Apply(repl));
    }

    // The changed ConfigMap in `backups` maps exactly the one replication
    // whose destination names it from that namespace.
    let hits = configmap_to_replications(&reader, &cm_meta("internal-ca", "backups"));
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].name, "offsite");
    assert_eq!(hits[0].namespace.as_deref(), Some("backups"));

    // The same name in an unreferenced namespace maps nothing.
    assert!(configmap_to_replications(&reader, &cm_meta("internal-ca", "elsewhere")).is_empty());
    // An unrelated ConfigMap maps nothing.
    assert!(configmap_to_replications(&reader, &cm_meta("some-other-cm", "backups")).is_empty());
}
