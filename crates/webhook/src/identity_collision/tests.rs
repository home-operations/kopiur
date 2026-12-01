use super::*;
use api::common::{Identity, RepositoryRef};
use api::snapshot_policy::{PvcSource, Source};
use serde_json::{Value, json};

fn spec_with(repo: RepositoryRef, identity: Option<Identity>, pvc: &str) -> SnapshotPolicySpec {
    SnapshotPolicySpec {
        repository: Some(repo),
        repositories: vec![],
        identity,
        sources: vec![Source {
            pvc: Some(PvcSource { name: pvc.into() }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        }],
        copy_method: Default::default(),
        volume_snapshot_class_name: None,
        staging: None,
        group_by: None,
        retention: None,
        default_deletion_policy: None,
        compression: None,
        files: None,
        extra_args: vec![],
        kopia_args: None,
        error_handling: None,
        upload: None,
        verification: None,
        preflight: None,
        suspend: false,
        hooks: None,
        mover: None,
        credential_projection: None,
        deletion: None,
        adoption: None,
    }
}

#[test]
fn repo_key_namespaced_uses_effective_namespace() {
    let r = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    assert_eq!(repo_key(&r, "billing"), "Repository/billing/nas");
    let explicit = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: Some("backups".into()),
    };
    assert_eq!(repo_key(&explicit, "billing"), "Repository/backups/nas");
}

#[test]
fn repo_key_cluster_is_namespace_free() {
    let r = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: None,
    };
    assert_eq!(repo_key(&r, "billing"), "ClusterRepository/shared");
}

#[test]
fn policy_identity_uses_name_namespace_and_pvc_path() {
    let spec = spec_with(
        RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        },
        None,
        "data",
    );
    let id = policy_identity_string("pg", "billing", &spec, None, None, None).unwrap();
    assert_eq!(id, "pg@billing:/pvc/data");
}

#[test]
fn policy_identity_honors_explicit_override() {
    let spec = spec_with(
        RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        },
        Some(Identity {
            username: Some("custom".into()),
            hostname: Some("host".into()),
        }),
        "data",
    );
    let id = policy_identity_string("pg", "billing", &spec, None, None, None).unwrap();
    assert_eq!(id, "custom@host:/pvc/data");
}

/// A `Client` whose every request returns the same canned JSON body — a
/// hermetic, no-cluster stand-in for `Api::get_opt`, mirroring
/// `handlers::tests::mock_list_client`.
fn mock_get_client(body: Value) -> Client {
    let svc = tower::service_fn(move |_req: http::Request<kube::client::Body>| {
        let body = body.clone();
        async move {
            let resp = http::Response::builder()
                .status(http::StatusCode::OK)
                .header("content-type", "application/json")
                .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    Client::new(svc, "test-ns")
}

/// A `Client` that routes by URI-path substring (first matching fragment
/// wins; unmatched paths get an empty list body). Mirrors
/// `handlers::tests::mock_path_client`.
fn mock_path_client(routes: Vec<(&'static str, Value)>) -> Client {
    let svc = tower::service_fn(move |req: http::Request<kube::client::Body>| {
        let path = req.uri().path().to_string();
        let body = routes
            .iter()
            .find(|(fragment, _)| path.contains(fragment))
            .map(|(_, b)| b.clone())
            .unwrap_or_else(|| json!({ "items": [] }));
        async move {
            let resp = http::Response::builder()
                .status(http::StatusCode::OK)
                .header("content-type", "application/json")
                .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    Client::new(svc, "test-ns")
}

/// Routes serving both referenced repositories (no `identityDefaults`) and
/// a stored single-repo policy `billing/pg-a` targeting
/// `ClusterRepository/shared` with a pinned explicit identity `pg@host`.
fn multi_collision_routes() -> Vec<(&'static str, Value)> {
    vec![
        // NOTE: listed before any bare "repositories/" fragment — the
        // cluster-scoped path also contains that substring.
        (
            "clusterrepositories/shared",
            json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "metadata": { "name": "shared" },
                "spec": {
                    "backend": { "filesystem": { "path": "/r" } },
                    "encryption": { "passwordSecretRef": { "name": "s", "namespace": "kopiur-system" } },
                    "allowedNamespaces": { "all": true },
                }
            }),
        ),
        (
            "repositories/nas",
            json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository",
                "metadata": { "name": "nas", "namespace": "billing" },
                "spec": {
                    "backend": { "filesystem": { "path": "/r" } },
                    "encryption": { "passwordSecretRef": { "name": "s" } },
                }
            }),
        ),
        (
            "snapshotpolicies",
            json!({ "items": [{
                    "metadata": { "name": "pg-a", "namespace": "billing" },
                    "spec": {
                        "repository": { "kind": "ClusterRepository", "name": "shared" },
                        "identity": { "username": "pg", "hostname": "host" },
                        "sources": [ { "pvc": { "name": "data" } } ],
                    }
                }] }),
        ),
    ]
}

fn multi_spec(identity: Option<Identity>) -> SnapshotPolicySpec {
    let mut v = json!({
        "repositories": [
            { "kind": "Repository", "name": "nas" },
            { "kind": "ClusterRepository", "name": "shared" },
        ],
        "sources": [ { "pvc": { "name": "data" } } ],
    });
    if let Some(id) = identity {
        v["identity"] = serde_json::to_value(id).unwrap();
    }
    serde_json::from_value(v).expect("spec fixture decodes")
}

#[tokio::test]
async fn multi_repo_overlap_in_one_repo_collides_naming_that_repo() {
    // The candidate resolves TWO (identity, repo_key) pairs; only the
    // `ClusterRepository/shared` pair overlaps the stored policy — the hit
    // names that member, not the harmless `Repository/billing/nas` one.
    let client = mock_path_client(multi_collision_routes());
    let spec = multi_spec(Some(Identity {
        username: Some("pg".into()),
        hostname: Some("host".into()),
    }));
    let collision = check_identity_collision(Some(&client), "pg-b", "billing", &spec, None, None)
        .await
        .expect("must collide");
    assert_eq!(collision.conflict, "billing/pg-a");
    assert_eq!(collision.repo_key, "ClusterRepository/shared");
    assert_eq!(collision.identity, "pg@host:/pvc/data");
}

#[tokio::test]
async fn same_identity_in_different_repositories_does_not_collide() {
    // Identical identity, but the candidate only targets
    // `Repository/billing/nas` while the stored policy writes
    // `ClusterRepository/shared` — separate snapshot histories, no
    // collision.
    let client = mock_path_client(multi_collision_routes());
    let spec = spec_with(
        RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        },
        Some(Identity {
            username: Some("pg".into()),
            hostname: Some("host".into()),
        }),
        "data",
    );
    assert_eq!(
        check_identity_collision(Some(&client), "pg-b", "billing", &spec, None, None).await,
        None
    );
}

#[tokio::test]
async fn single_repo_collision_behaves_exactly_as_before() {
    // N = 1 ≡ the old behavior: a single-repo candidate colliding with the
    // stored single-repo policy in the same repository.
    let client = mock_path_client(multi_collision_routes());
    let spec = spec_with(
        RepositoryRef {
            kind: RepositoryKind::ClusterRepository,
            name: "shared".into(),
            namespace: None,
        },
        Some(Identity {
            username: Some("pg".into()),
            hostname: Some("host".into()),
        }),
        "data",
    );
    let collision = check_identity_collision(Some(&client), "pg-b", "billing", &spec, None, None)
        .await
        .expect("must collide");
    assert_eq!(collision.conflict, "billing/pg-a");
    assert_eq!(collision.repo_key, "ClusterRepository/shared");
}

#[tokio::test]
async fn cluster_repo_defaults_for_resolves_a_namespaced_repository() {
    // M5: `RepositorySpec` now carries `identityDefaults` too, so the lookup
    // must do a NAMESPACED get (not `Api::all`, which only makes sense for the
    // cluster-scoped kind) for `kind: Repository`.
    let body = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "billing" },
        "spec": {
            "backend": { "filesystem": { "path": "/r" } },
            "encryption": { "passwordSecretRef": { "name": "s" } },
            "identityDefaults": { "cluster": "east" },
        }
    });
    let client = mock_get_client(body);
    let repo_ref = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    // No explicit ref namespace: falls back to the policy's own (owner) namespace.
    let defaults = cluster_repo_defaults_for(&client, &repo_ref, "billing").await;
    assert_eq!(
        defaults.expect("identityDefaults").cluster.as_deref(),
        Some("east")
    );
}

/// Site 5 of 5 (#451): the collision guard. Before the shared derivation,
/// EVERY stream policy in a namespace resolved the same pathless identity
/// `<name>@<namespace>` — so the guard both raised collisions that were not
/// real (two stream policies dumping different files) and, because a pathless
/// identity compares unequal to a path-bearing one, missed the real collision
/// between a stream policy and a PVC policy at the same `username@hostname`.
#[test]
fn a_stream_policy_resolves_its_stream_root_identity() {
    let spec: SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
        "repository": { "kind": "Repository", "name": "nas" },
        "sources": [{
            "stream": {
                "fileName": "postgres.sql",
                "workloadExec": {
                    "podSelector": { "matchLabels": { "app": "postgres" } },
                    "command": ["sh", "-ec", "pg_dumpall"],
                },
            },
            // Materialized by the API server from the CRD schema defaults.
            "readOnly": true,
            "sourcePathStrategy": "PvcName",
        }],
    }))
    .expect("a valid stream SnapshotPolicySpec");
    assert_eq!(
        policy_identity_string("pg", "db", &spec, None, None, None).as_deref(),
        Some("pg@db:/stream/postgres.sql")
    );
}

/// The consequence that made the collapse unsafe: two stream policies with the
/// SAME name shape but DIFFERENT files must resolve to different identities,
/// and a stream policy must not be indistinguishable from a volume policy.
#[test]
fn two_stream_policies_with_different_files_do_not_collide() {
    let spec_for = |file: &str| -> SnapshotPolicySpec {
        serde_json::from_value(serde_json::json!({
            "repository": { "kind": "Repository", "name": "nas" },
            "identity": { "username": "shared", "hostname": "db" },
            "sources": [{
                "stream": {
                    "fileName": file,
                    "workloadExec": {
                        "podSelector": { "matchLabels": { "app": "postgres" } },
                        "command": ["sh", "-ec", "pg_dumpall"],
                    },
                },
                "readOnly": true,
                "sourcePathStrategy": "PvcName",
            }],
        }))
        .unwrap()
    };
    let a = policy_identity_string("a", "db", &spec_for("pg.sql"), None, None, None);
    let b = policy_identity_string("b", "db", &spec_for("mysql.sql"), None, None, None);
    assert_eq!(a.as_deref(), Some("shared@db:/stream/pg.sql"));
    assert_eq!(b.as_deref(), Some("shared@db:/stream/mysql.sql"));
    assert_ne!(a, b, "a pathless collapse made these one identity");
}
