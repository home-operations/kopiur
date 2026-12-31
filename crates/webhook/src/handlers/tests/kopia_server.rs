//! Admission around a repository behind a kopia server, on both kinds.

use super::*;

const KINDS: [&str; 2] = ["Repository", "ClusterRepository"];

fn server_backend(url: &str, mode: &str) -> Value {
    json!({ "kopiaServer": {
        "url": url,
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } },
        "snapshotIdentity": mode,
    } })
}

fn s3() -> Value {
    json!({ "s3": { "bucket": "live", "endpoint": "s3.local" } })
}

/// A repository spec valid for both kinds: `Repository` ignores
/// `allowedNamespaces`, which the API server would have pruned.
fn repo_spec(backend: Value, extra: Value) -> Value {
    let mut spec = json!({ "backend": backend, "allowedNamespaces": { "all": true } });
    for (k, v) in extra.as_object().unwrap() {
        spec[k] = v.clone();
    }
    spec
}

fn repo_body(kind: &str, backend: Value) -> Value {
    let mut extra = json!({});
    if backend.get("kopiaServer").is_none() {
        extra = json!({ "encryption": { "passwordSecretRef": { "name": "pw" } } });
    }
    let mut metadata = json!({ "name": "nas", "uid": "u-1" });
    if kind == "Repository" {
        metadata["namespace"] = json!("billing");
    }
    json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
            "metadata": metadata, "spec": repo_spec(backend, extra) })
}

/// The API server holding one repository `nas` of `kind`, and the namespace the
/// tenancy gate reads.
fn client_with(kind: &str, backend: Value) -> Client {
    let body = repo_body(kind, backend);
    let path = match kind {
        "Repository" => "/repositories/nas",
        _ => "/clusterrepositories/nas",
    };
    let namespace = json!({ "apiVersion": "v1", "kind": "Namespace",
                            "metadata": { "name": "billing" } });
    mock_path_client(vec![
        (path, body),
        ("/api/v1/namespaces/billing", namespace),
    ])
}

fn request(kind: &str, spec: Value) -> AdmissionRequest<DynamicObject> {
    Review::create(kind, "x", Some("billing"), spec).request()
}

async fn allowed(req: &AdmissionRequest<DynamicObject>, client: Option<&Client>, why: &str) {
    let resp = dispatch(req, client).await;
    assert!(resp.allowed, "{why}: {}", resp.result.message);
    assert_eq!(resp.warnings, None, "{why}");
}

async fn denied(req: &AdmissionRequest<DynamicObject>, client: Option<&Client>, needles: &[&str]) {
    let resp = dispatch(req, client).await;
    assert!(!resp.allowed, "expected a denial naming {needles:?}");
    for needle in needles {
        assert!(
            resp.result.message.contains(needle),
            "{needle}: {}",
            resp.result.message
        );
    }
}

#[tokio::test]
async fn a_server_repository_is_admitted_and_its_refused_fields_are_not() {
    for kind in KINDS {
        let server = || server_backend("https://kopia:51515", "PerPolicy");
        allowed(&request(kind, repo_spec(server(), json!({}))), None, kind).await;
        let extra = json!({
            "encryption": { "passwordSecretRef": { "name": "pw" } },
            "create": { "enabled": true },
        });
        // Both problems in one answer.
        denied(
            &request(kind, repo_spec(server(), extra)),
            None,
            &["spec.encryption does not work", "spec.create does not work"],
        )
        .await;
        denied(
            &request(kind, repo_spec(s3(), json!({}))),
            None,
            &["spec.encryption is missing"],
        )
        .await;
    }
}

#[tokio::test]
async fn switching_between_storage_and_a_server_is_denied() {
    let enc = json!({ "encryption": { "passwordSecretRef": { "name": "pw" } } });
    for kind in KINDS {
        let direct = repo_spec(s3(), enc.clone());
        let server = repo_spec(
            server_backend("https://kopia:51515", "PerPolicy"),
            json!({}),
        );
        for (old, new) in [(&direct, &server), (&server, &direct)] {
            let req =
                Review::update(kind, "nas", Some("billing"), new.clone(), old.clone()).request();
            denied(&req, None, &["spec.backend cannot change from"]).await;
        }
    }
}

#[tokio::test]
async fn a_new_server_url_needs_the_acknowledgement() {
    let at = |url: &str| repo_spec(server_backend(url, "PerPolicy"), json!({}));
    let (old, new) = (at("https://old:51515"), at("https://new:51515"));
    let update = |kind: &str| {
        Review::update(kind, "nas", Some("billing"), new.clone(), old.clone())
            .old_status(json!({ "uniqueId": "kopia-server:https://old:51515" }))
    };
    for kind in KINDS {
        denied(
            &update(kind).request(),
            None,
            &["kopiur.home-operations.com/allow-server-url-change: https://new:51515"],
        )
        .await;
        let ack = |url: &str| json!({ "kopiur.home-operations.com/allow-server-url-change": url });
        allowed(
            &update(kind).annotations(ack("https://new:51515")).request(),
            None,
            kind,
        )
        .await;
        denied(
            &update(kind).annotations(ack("true")).request(),
            None,
            &["same repository"],
        )
        .await;
        // Never connected: fixing a typo needs no annotation.
        let first = Review::update(kind, "nas", Some("billing"), new.clone(), old.clone());
        allowed(&first.request(), None, kind).await;
    }
}

/// Every object that needs the storage, with the field its denial must lead with.
fn storage_consumers(kind: &str) -> Vec<(&'static str, Value, &'static str)> {
    let nas = json!({ "kind": kind, "name": "nas" });
    let other = json!({ "kind": "Repository", "name": "not-there-yet" });
    let cron = json!({ "cron": "0 4 * * *" });
    vec![
        (
            "Maintenance",
            json!({ "repository": nas, "ownership": { "owner": "o" },
                    "schedule": { "quick": cron, "full": cron } }),
            "spec.repository",
        ),
        (
            "RepositoryReplication",
            json!({ "sourceRef": nas, "schedule": cron,
                    "destination": { "s3": { "bucket": "offsite" } } }),
            "spec.sourceRef",
        ),
        // Denied even though the other side cannot be read yet.
        (
            "SnapshotReplication",
            json!({ "sourceRef": nas, "destinationRef": other, "schedule": cron }),
            "spec.sourceRef",
        ),
        (
            "SnapshotReplication",
            json!({ "sourceRef": other, "destinationRef": nas, "schedule": cron }),
            "spec.destinationRef",
        ),
        (
            "Repository",
            repo_spec_with_seed(json!({ "from": { "repository": nas } })),
            "spec.seed.from.repository",
        ),
    ]
}

#[tokio::test]
async fn objects_that_need_the_storage_cannot_use_a_server() {
    for repo_kind in KINDS {
        let server = client_with(repo_kind, server_backend("https://kopia", "PerPolicy"));
        let direct = client_with(repo_kind, s3());
        for (kind, spec, field) in storage_consumers(repo_kind) {
            let req = request(kind, spec);
            let lead = format!("{field} is {repo_kind} nas, which is reached through");
            denied(&req, Some(&server), &[&lead]).await;
            let resp = dispatch(&req, Some(&direct)).await;
            assert!(resp.allowed, "{kind} {field}: {}", resp.result.message);
        }
    }
}

#[tokio::test]
async fn a_cluster_repository_cannot_seed_from_a_server_either() {
    let nas = json!({ "kind": "ClusterRepository", "name": "nas" });
    let mut spec = repo_spec_with_seed(json!({ "from": { "repository": nas } }));
    spec["allowedNamespaces"] = json!({ "all": true });
    let req = request("ClusterRepository", spec);
    let server = client_with(
        "ClusterRepository",
        server_backend("https://kopia", "PerPolicy"),
    );
    denied(
        &req,
        Some(&server),
        &["spec.seed.from.repository is ClusterRepository nas"],
    )
    .await;
    let direct = client_with("ClusterRepository", s3());
    allowed(&req, Some(&direct), "direct").await;
}

/// A finalizer has to come off even when the object would be refused today.
#[tokio::test]
async fn an_object_being_deleted_is_not_refused() {
    let server = client_with("Repository", server_backend("https://kopia", "PerPolicy"));
    for (kind, spec, _) in storage_consumers("Repository") {
        if kind == "Repository" {
            continue;
        }
        let mut review = Review::update(kind, "x", Some("billing"), spec.clone(), spec).json();
        review["request"]["object"]["metadata"]["deletionTimestamp"] =
            json!("2026-01-01T00:00:00Z");
        let review: kube::core::admission::AdmissionReview<DynamicObject> =
            serde_json::from_value(review).unwrap();
        let resp = dispatch(&review.try_into().unwrap(), Some(&server)).await;
        assert!(resp.allowed, "{kind}: {}", resp.result.message);
    }
}

#[tokio::test]
async fn login_mode_refuses_the_parallel_snapshots_limit() {
    for repo_kind in KINDS {
        let nas = json!({ "kind": repo_kind, "name": "nas" });
        let single = json!({ "repository": nas });
        let multi = json!({ "repositories": [ { "kind": "Repository", "name": "absent" }, nas ] });
        for mut spec in [single, multi] {
            spec["sources"] = json!([ { "pvc": { "name": "data" } } ]);
            let unlimited = request("SnapshotPolicy", spec.clone());
            spec["upload"] = json!({ "maxParallelSnapshots": 2 });
            let limited = request("SnapshotPolicy", spec);
            let login = client_with(repo_kind, server_backend("https://kopia", "Login"));
            denied(
                &limited,
                Some(&login),
                &[
                    "spec.upload.maxParallelSnapshots cannot be used with",
                    repo_kind,
                ],
            )
            .await;
            assert!(dispatch(&unlimited, Some(&login)).await.allowed);
            for backend in [server_backend("https://kopia", "PerPolicy"), s3()] {
                let client = client_with(repo_kind, backend);
                let resp = dispatch(&limited, Some(&client)).await;
                assert!(resp.allowed, "{}", resp.result.message);
            }
        }
    }
}

/// Whoever may edit the Repository picks the Secret's name and the server it goes to, so
/// it gets none from another namespace.
#[tokio::test]
async fn a_server_repository_cannot_be_used_from_another_namespace() {
    let foreign = json!({ "kind": "Repository", "name": "nas", "namespace": "team-a" });
    let sources = json!([{ "pvc": { "name": "data" } }]);
    let policy_spec = json!({ "repository": foreign, "sources": sources });
    let policy = json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy", "metadata": { "name": "pg", "namespace": "billing" },
        "spec": policy_spec });
    let target = json!({ "pvcRef": { "name": "data" } });
    let identity = json!({ "identity": { "username": "pg", "hostname": "billing",
                                         "sourcePath": "/pvc/data" } });
    let requests = [
        request("SnapshotPolicy", policy_spec.clone()),
        request(
            "Restore",
            json!({ "source": identity, "target": target, "repository": foreign }),
        ),
        request(
            "Restore",
            json!({ "source": { "fromPolicy": { "name": "pg" } }, "target": target }),
        ),
        request("Snapshot", json!({ "policyRef": { "name": "pg" } })),
    ];
    let client = |backend: Value| {
        let mut repo = repo_body("Repository", backend);
        repo["metadata"]["namespace"] = json!("team-a");
        mock_path_client(vec![
            ("/repositories/nas", repo),
            ("/snapshotpolicies/pg", policy.clone()),
        ])
    };
    for req in &requests {
        let server = client(server_backend("https://kopia", "PerPolicy"));
        denied(
            req,
            Some(&server),
            &["Repository team-a/nas", "billing", "ClusterRepository"],
        )
        .await;
        let resp = dispatch(req, Some(&client(s3()))).await;
        assert!(resp.allowed, "direct storage: {}", resp.result.message);
    }
    // In its own namespace, and as a ClusterRepository, it is fine.
    for repo_kind in KINDS {
        let spec =
            json!({ "repository": { "kind": repo_kind, "name": "nas" }, "sources": sources });
        let own = client_with(repo_kind, server_backend("https://kopia", "PerPolicy"));
        let resp = dispatch(&request("SnapshotPolicy", spec), Some(&own)).await;
        assert!(resp.allowed, "{repo_kind}: {}", resp.result.message);
    }
}
