use super::*;

#[tokio::test]
async fn repository_replication_from_a_missing_cluster_repository_is_admitted() {
    // The exact shape of the reporter's apply (#677).
    assert_admitted_with_missing_warning(
        admission_request(
            "RepositoryReplication",
            replication_spec("ClusterRepository"),
        ),
        "spec.sourceRef",
    )
    .await;
}

#[tokio::test]
async fn repository_replication_from_a_missing_repository_is_admitted() {
    assert_admitted_with_missing_warning(
        admission_request("RepositoryReplication", replication_spec("Repository")),
        "spec.sourceRef",
    )
    .await;
}

#[tokio::test]
async fn a_cluster_repository_read_failure_still_fails_closed() {
    // Only a 404 is "missing". A 403/500 is an unreadable tenancy gate,
    // and the gate keeps failing closed — an RBAC or apiserver fault must
    // never open the allowedNamespaces boundary.
    for (code, reason) in [(403, "Forbidden"), (500, "InternalError")] {
        let client = status_client(code, reason);
        let resp = dispatch(
            &admission_request(
                "RepositoryReplication",
                replication_spec("ClusterRepository"),
            ),
            Some(&client),
        )
        .await;
        assert!(!resp.allowed, "{code} must still deny");
        assert!(
            resp.result
                .message
                .contains("cannot read ClusterRepository"),
            "{}",
            resp.result.message
        );
    }
}

#[tokio::test]
async fn snapshot_policy_on_a_missing_cluster_repository_is_admitted() {
    let spec = json!({
        "repository": { "kind": "ClusterRepository", "name": "onsite" },
        "sources": [ { "pvc": { "name": "data" } } ],
    });
    assert_admitted_with_missing_warning(
        admission_request("SnapshotPolicy", spec),
        "spec.repository",
    )
    .await;
}

#[tokio::test]
async fn multi_repo_snapshot_policy_names_the_missing_member() {
    let spec = json!({
        "repositories": [
            { "kind": "ClusterRepository", "name": "a" },
            { "kind": "ClusterRepository", "name": "b" },
        ],
        "sources": [ { "pvc": { "name": "data" } } ],
    });
    assert_admitted_with_missing_warning(
        admission_request("SnapshotPolicy", spec),
        "spec.repositories",
    )
    .await;
}

#[tokio::test]
async fn restore_from_a_missing_cluster_repository_is_admitted() {
    let spec = json!({
        "source": { "identity": { "username": "app", "hostname": "billing", "sourcePath": "/pvc/data" } },
        "repository": { "kind": "ClusterRepository", "name": "onsite" },
        "target": { "pvcRef": { "name": "out" } },
    });
    assert_admitted_with_missing_warning(restore_create_request(spec), "spec.repository").await;
}

#[tokio::test]
async fn restore_from_a_missing_policy_is_admitted() {
    // The fromPolicy referent read was already best-effort; pin it so a
    // refactor onto the shared helper cannot regress it into a deny.
    let client = not_found_client();
    let resp = dispatch(
        &restore_create_request(from_policy_restore(None)),
        Some(&client),
    )
    .await;
    assert!(resp.allowed, "{}", resp.result.message);
}

#[tokio::test]
async fn maintenance_on_a_missing_cluster_repository_is_admitted() {
    let spec = json!({
        "repository": { "kind": "ClusterRepository", "name": "onsite" },
        "ownership": { "owner": "kopiur/onsite" },
        "schedule": {
            "quick": { "cron": "0 */6 * * *" },
            "full": { "cron": "0 3 * * 0" },
        },
    });
    assert_admitted_with_missing_warning(admission_request("Maintenance", spec), "spec.repository")
        .await;
}

#[tokio::test]
async fn snapshot_replication_with_both_refs_missing_is_admitted_and_names_both() {
    let spec = || {
        snapshot_replication_spec(json!({
            "sourceRef": { "kind": "ClusterRepository", "name": "onsite" },
            "destinationRef": { "kind": "Repository", "name": "offsite" },
        }))
    };
    assert_admitted_with_missing_warning(
        admission_request("SnapshotReplication", spec()),
        "spec.sourceRef",
    )
    .await;
    assert_admitted_with_missing_warning(
        admission_request("SnapshotReplication", spec()),
        "spec.destinationRef",
    )
    .await;
}

#[tokio::test]
async fn repository_seeding_from_a_missing_cluster_repository_is_admitted() {
    let spec = repo_spec_with_seed(json!({
        "from": { "repository": { "kind": "ClusterRepository", "name": "offsite" } }
    }));
    assert_admitted_with_missing_warning(
        admission_request("Repository", spec),
        "spec.seed.from.repository",
    )
    .await;
}

#[tokio::test]
async fn snapshot_with_a_missing_policy_is_admitted() {
    let client = not_found_client();
    let req = snapshot_create_request(json!({}), json!({ "policyRef": { "name": "nightly" } }));
    let resp = dispatch(&req, Some(&client)).await;
    assert!(resp.allowed, "{}", resp.result.message);
}
