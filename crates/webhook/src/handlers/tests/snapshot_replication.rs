use super::*;

// --- SnapshotReplication (M6) ----------------------------------------------

/// A namespaced `Repository` body for `resolve_source_backend`.
fn repo_body(name: &str, backend: Value) -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": "kopiur-system" },
        "spec": {
            "backend": backend,
            "encryption": { "passwordSecretRef": { "name": "creds" } },
        }
    })
}

/// A `SnapshotPolicyList` with one policy targeting `Repository/dst` in the
/// CR's namespace, with a pinned resolved identity `pg@billing:/pvc/data`.
fn dest_policy_list() -> Value {
    json!({
        "items": [{
            "metadata": { "name": "pg", "namespace": "kopiur-system" },
            "spec": {
                "repository": { "kind": "Repository", "name": "dst" },
                "sources": [ { "pvc": { "name": "data" } } ]
            },
            "status": { "resolved": {
                "identity": { "username": "pg", "hostname": "billing" },
                "sources": [ { "pvc": "kopiur-system/data", "sourcePath": "/pvc/data" } ]
            } }
        }]
    })
}

#[tokio::test]
async fn snapshot_replication_dispatch_routes_the_kind() {
    // The dispatch match has an `other => allow` fallback, so a MISSING arm
    // would silently admit anything. An invalid spec being denied proves the
    // kind is routed to its handler.
    let spec = snapshot_replication_spec(json!({ "schedule": { "cron": "not a cron" } }));
    let req = admission_request("SnapshotReplication", spec);
    let resp = dispatch(&req, None).await;
    assert!(
        !resp.allowed,
        "an invalid SnapshotReplication must be denied — a missed dispatch arm admits silently"
    );
    assert!(
        resp.result.message.contains("invalid cron"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn snapshot_replication_without_client_degrades_to_admit() {
    // Repository refs are not tenancy-gated, and every resolved-backend
    // check is best-effort: no client => admit (same posture as
    // handle_repository_replication).
    let req = admission_request("SnapshotReplication", snapshot_replication_spec(json!({})));
    let resp = dispatch(&req, None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    assert!(resp.warnings.is_none(), "{:?}", resp.warnings);
}

#[tokio::test]
async fn snapshot_replication_tenancy_fails_closed_naming_the_denied_ref() {
    // A ClusterRepository ref with no client to resolve its gate denies
    // fail-closed — and the message must say WHICH ref was denied.
    let source_cluster = snapshot_replication_spec(json!({
        "sourceRef": { "kind": "ClusterRepository", "name": "shared" },
    }));
    let resp = dispatch(
        &admission_request("SnapshotReplication", source_cluster),
        None,
    )
    .await;
    assert!(!resp.allowed);
    assert!(
        resp.result.message.starts_with("spec.sourceRef: "),
        "{:?}",
        resp.result.message
    );
    assert!(resp.result.message.contains("denying"));

    let dest_cluster = snapshot_replication_spec(json!({
        "destinationRef": { "kind": "ClusterRepository", "name": "offsite" },
    }));
    let resp = dispatch(
        &admission_request("SnapshotReplication", dest_cluster),
        None,
    )
    .await;
    assert!(!resp.allowed);
    assert!(
        resp.result.message.starts_with("spec.destinationRef: "),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn snapshot_replication_same_resolved_storage_is_denied() {
    // Two DIFFERENT refs, but every GET resolves to the same filesystem
    // backend — the copy would read and write one repository.
    let client = mock_list_client(repo_body(
        "either",
        json!({ "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "repo-pvc" } } } }),
    ));
    let req = admission_request("SnapshotReplication", snapshot_replication_spec(json!({})));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    let msg = resp.result.message;
    assert!(msg.contains("same Filesystem storage"), "{msg:?}");
    assert!(msg.contains("Repository src"), "{msg:?}");
    assert!(msg.contains("Repository dst"), "{msg:?}");
}

#[tokio::test]
async fn snapshot_replication_fs_mount_path_collision_is_denied() {
    // Two genuinely different filesystem repos (distinct PVCs — they PASS
    // the same-storage check) that both mount at the default /repo: the
    // mover pod cannot carry two volumeMounts at one mountPath.
    let client = mock_path_client(vec![
        (
            "repositories/src",
            repo_body(
                "src",
                json!({ "filesystem": {
                        "path": "/repo", "volume": { "pvc": { "name": "src-pvc" } },
                    } }),
            ),
        ),
        (
            "repositories/dst",
            repo_body(
                "dst",
                json!({ "filesystem": {
                        "path": "/repo", "volume": { "pvc": { "name": "dst-pvc" } },
                    } }),
            ),
        ),
    ]);
    let req = admission_request("SnapshotReplication", snapshot_replication_spec(json!({})));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    let msg = resp.result.message;
    assert!(msg.contains("both mount at \"/repo\""), "{msg:?}");
    assert!(msg.contains("different backend.path"), "{msg:?}");

    // Distinct paths: admitted (all other checks pass).
    let client = mock_path_client(vec![
        (
            "repositories/src",
            repo_body(
                "src",
                json!({ "filesystem": {
                        "path": "/repo", "volume": { "pvc": { "name": "src-pvc" } },
                    } }),
            ),
        ),
        (
            "repositories/dst",
            repo_body(
                "dst",
                json!({ "filesystem": {
                        "path": "/repo-dst", "volume": { "pvc": { "name": "dst-pvc" } },
                    } }),
            ),
        ),
    ]);
    let req = admission_request("SnapshotReplication", snapshot_replication_spec(json!({})));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
}

#[tokio::test]
async fn snapshot_replication_same_kind_auth_mix_is_denied() {
    // Same-kind S3 pair mixing workloadIdentity (source) with a static
    // Secret (destination): the shared validate_replication_auth rule.
    let client = mock_path_client(vec![
        (
            "repositories/src",
            repo_body(
                "src",
                json!({ "s3": {
                        "bucket": "b", "endpoint": "https://minio-a",
                        "auth": { "workloadIdentity": { "serviceAccountName": "wi-sa" } },
                    } }),
            ),
        ),
        (
            "repositories/dst",
            repo_body(
                "dst",
                json!({ "s3": {
                        "bucket": "b", "endpoint": "https://minio-b",
                        "auth": { "secretRef": { "name": "s3-creds" } },
                    } }),
            ),
        ),
    ]);
    let req = admission_request("SnapshotReplication", snapshot_replication_spec(json!({})));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.result.message.contains("cannot mix"),
        "{:?}",
        resp.result.message
    );
}

/// Routes for the overlap tests: two distinct filesystem repositories plus
/// a destination-side policy with identity `pg@billing:/pvc/data`.
fn overlap_routes() -> Vec<(&'static str, Value)> {
    vec![
        (
            "repositories/src",
            repo_body("src", json!({ "filesystem": { "path": "/a" } })),
        ),
        (
            "repositories/dst",
            repo_body("dst", json!({ "filesystem": { "path": "/b" } })),
        ),
        ("snapshotpolicies", dest_policy_list()),
    ]
}

#[tokio::test]
async fn snapshot_replication_overlap_without_mirror_source_warns() {
    let client = mock_path_client(overlap_routes());
    let spec = snapshot_replication_spec(json!({
        "selection": { "identities": { "include": [ { "username": "pg" } ] } },
    }));
    let resp = dispatch(
        &admission_request("SnapshotReplication", spec),
        Some(&client),
    )
    .await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    let warnings = resp.warnings.expect("overlap must warn");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("pg@billing:/pvc/data") && w.contains("exclude")),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn snapshot_replication_overlap_with_mirror_source_is_denied() {
    let client = mock_path_client(overlap_routes());
    let spec = snapshot_replication_spec(json!({
        "selection": { "identities": { "include": [ { "username": "pg" } ] } },
        "pruning": { "mirrorSource": {} },
    }));
    let resp = dispatch(
        &admission_request("SnapshotReplication", spec),
        Some(&client),
    )
    .await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    let msg = resp.result.message;
    assert!(msg.contains("pg@billing:/pvc/data"), "{msg:?}");
    assert!(msg.contains("mirrorSource"), "{msg:?}");
    assert!(msg.contains("exclude"), "{msg:?}");
}

#[tokio::test]
async fn snapshot_replication_selection_missing_the_policy_admits_cleanly() {
    // The same destination-side policy exists, but the selection names a
    // different username — no overlap, no warning.
    let client = mock_path_client(overlap_routes());
    let spec = snapshot_replication_spec(json!({
        "selection": { "identities": { "include": [ { "username": "redis" } ] } },
        "pruning": { "mirrorSource": {} },
    }));
    let resp = dispatch(
        &admission_request("SnapshotReplication", spec),
        Some(&client),
    )
    .await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    assert!(resp.warnings.is_none(), "{:?}", resp.warnings);
}

// --- API-3: every source/destination pair problem in ONE denial ------------
//
// The arbiter's fixture (two same-path filesystem backends with an auth mix)
// cannot exist — filesystem backends carry no auth — so the doubly-bad pair
// here is the closest real one: the SAME S3 storage reached with a
// workload-identity source and a static-Secret destination. That fails the
// same-storage rule AND the auth-mix rule; both are reported, in check order.

const SAME_S3_ENDPOINT: &str = "https://minio-a";

fn s3_wi() -> Value {
    json!({ "s3": {
        "bucket": "b", "endpoint": SAME_S3_ENDPOINT,
        "auth": { "workloadIdentity": { "serviceAccountName": "wi-sa" } },
    } })
}

fn s3_static() -> Value {
    json!({ "s3": {
        "bucket": "b", "endpoint": SAME_S3_ENDPOINT,
        "auth": { "secretRef": { "name": "s3-creds" } },
    } })
}

/// Assert `msg` (the joined denial) carries the same-storage rejection, then
/// the auth-mix rejection — exactly two problems, in check order.
fn assert_same_storage_then_auth(msg: &str, same_storage: &str) {
    let problems: Vec<&str> = msg.split("; ").collect();
    assert_eq!(problems.len(), 2, "{msg:?}");
    assert!(problems[0].contains(same_storage), "{msg:?}");
    assert!(problems[1].contains("cannot mix"), "{msg:?}");
}

#[tokio::test]
async fn repository_replication_doubly_bad_pair_reports_all_errors() {
    let client = mock_list_client(repo_body("onsite", s3_wi()));
    let spec = json!({
        "sourceRef": { "kind": "Repository", "name": "onsite" },
        "destination": s3_static(),
        "schedule": { "cron": "0 4 * * *" },
    });
    let req = admission_request("RepositoryReplication", spec);
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert_same_storage_then_auth(&resp.result.message, "same S3 target as the source");
}

#[tokio::test]
async fn snapshot_replication_doubly_bad_pair_reports_all_errors() {
    let client = mock_path_client(vec![
        ("repositories/src", repo_body("src", s3_wi())),
        ("repositories/dst", repo_body("dst", s3_static())),
    ]);
    let req = admission_request("SnapshotReplication", snapshot_replication_spec(json!({})));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "{:?}", resp.result.message);
    assert_same_storage_then_auth(&resp.result.message, "use the same S3 storage");
}
