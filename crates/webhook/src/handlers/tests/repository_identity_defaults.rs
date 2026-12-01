use super::*;

// --- repository identityDefaults edit guard -------------------------------

/// Build an UPDATE `AdmissionRequest` for a `ClusterRepository` (cluster-scoped:
/// no namespace), with the new object (spec + annotations) and the `oldObject`
/// spec. Used by the identityDefaults-edit-guard tests.
fn update_cluster_repository_request(
    name: &str,
    new_spec: Value,
    new_annotations: Value,
    old_spec: Value,
) -> AdmissionRequest<DynamicObject> {
    let review = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": "test-uid",
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": "ClusterRepository" },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "clusterrepositories" },
            "name": name,
            "operation": "UPDATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "metadata": { "name": name, "annotations": new_annotations },
                "spec": new_spec,
            },
            "oldObject": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "metadata": { "name": name },
                "spec": old_spec,
            }
        }
    });
    let review: kube::core::admission::AdmissionReview<DynamicObject> =
        serde_json::from_value(review).unwrap();
    review.try_into().unwrap()
}

fn cluster_repository_spec(cluster: &str) -> Value {
    json!({
        "backend": { "filesystem": { "path": "/r" } },
        "encryption": { "passwordSecretRef": { "name": "s", "namespace": "kopia-system" } },
        "allowedNamespaces": { "all": true },
        "identityDefaults": { "cluster": cluster }
    })
}

fn repository_spec(cluster: &str) -> Value {
    json!({
        "backend": { "filesystem": { "path": "/r" } },
        "encryption": { "passwordSecretRef": { "name": "s" } },
        "identityDefaults": { "cluster": cluster }
    })
}

/// Build an UPDATE `AdmissionRequest` for a namespaced `Repository`, with the
/// new object (spec + annotations) and the `oldObject` spec. Mirrors
/// `update_cluster_repository_request`; used by the identityDefaults-edit-guard
/// tests below.
fn update_repository_request(
    namespace: &str,
    name: &str,
    new_spec: Value,
    new_annotations: Value,
    old_spec: Value,
) -> AdmissionRequest<DynamicObject> {
    let review = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": "test-uid",
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": "Repository" },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "repositories" },
            "name": name,
            "namespace": namespace,
            "operation": "UPDATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository",
                "metadata": { "name": name, "namespace": namespace, "annotations": new_annotations },
                "spec": new_spec,
            },
            "oldObject": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository",
                "metadata": { "name": name, "namespace": namespace },
                "spec": old_spec,
            }
        }
    });
    let review: kube::core::admission::AdmissionReview<DynamicObject> =
        serde_json::from_value(review).unwrap();
    review.try_into().unwrap()
}

/// A `SnapshotPolicyList` LIST response with a single consumer referencing
/// `repo_name` (as `repo_kind`: `"ClusterRepository"` or `"Repository"`), with
/// or without snapshot history, and no `spec.identity` override.
fn consumer_policy_list(
    namespace: &str,
    name: &str,
    repo_kind: &str,
    repo_name: &str,
    has_history: bool,
) -> Value {
    let mut status = json!({});
    if has_history {
        status["lastSuccessfulSnapshot"] = json!("2026-06-19T00:00:00Z");
    }
    json!({
        "items": [{
            "metadata": { "name": name, "namespace": namespace },
            "spec": {
                "repository": { "kind": repo_kind, "name": repo_name },
                "sources": [ { "pvc": { "name": "data" } } ]
            },
            "status": status
        }]
    })
}

#[tokio::test]
async fn cluster_repository_identity_defaults_change_with_history_denied() {
    // A consumer with existing history references THIS ClusterRepository and
    // doesn't pin identity — editing identityDefaults would silently re-identify
    // it on its next backup.
    let client = mock_list_client(consumer_policy_list(
        "billing",
        "pg",
        "ClusterRepository",
        "shared",
        true,
    ));
    let req = update_cluster_repository_request(
        "shared",
        cluster_repository_spec("west"),
        json!({}),
        cluster_repository_spec("east"),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "must deny: {:?}", resp.result.message);
    assert!(
        resp.result.message.contains("billing/pg"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn cluster_repository_identity_defaults_change_acked_allowed_with_warning() {
    let client = mock_list_client(consumer_policy_list(
        "billing",
        "pg",
        "ClusterRepository",
        "shared",
        true,
    ));
    let req = update_cluster_repository_request(
        "shared",
        cluster_repository_spec("west"),
        json!({ "kopiur.home-operations.com/allow-identity-change": "intentional" }),
        cluster_repository_spec("east"),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(
        resp.allowed,
        "acknowledged change must be allowed: {:?}",
        resp.result.message
    );
    let warnings = resp.warnings.unwrap_or_default();
    assert!(
        warnings.iter().any(|w| w.contains("billing/pg")),
        "expected a warning naming the re-identified consumer: {warnings:?}"
    );
}

#[tokio::test]
async fn cluster_repository_no_identity_defaults_change_is_allowed_without_warning() {
    // No client at all: the guard must short-circuit before ever asking for one.
    let req = update_cluster_repository_request(
        "shared",
        cluster_repository_spec("east"),
        json!({}),
        cluster_repository_spec("east"),
    );
    let resp = dispatch(&req, None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.warnings.is_none(),
        "unchanged identityDefaults must not warn: {:?}",
        resp.warnings
    );
}

#[tokio::test]
async fn cluster_repository_identity_defaults_change_without_client_degrades_to_allow() {
    // A real change, but no client to list consumers with — fail open (same
    // posture as the fork/collision guards): a repository apply must not wedge
    // on a webhook that can't reach the API server for a best-effort check.
    let req = update_cluster_repository_request(
        "shared",
        cluster_repository_spec("west"),
        json!({}),
        cluster_repository_spec("east"),
    );
    let resp = dispatch(&req, None).await;
    assert!(
        resp.allowed,
        "no client => degrade to allow: {:?}",
        resp.result.message
    );
}

// --- Repository identityDefaults edit guard (M5) --------------------------

#[tokio::test]
async fn repository_identity_defaults_change_with_history_denied() {
    // A consumer with existing history references THIS Repository (same
    // namespace) and doesn't pin identity — editing identityDefaults would
    // silently re-identify it on its next backup.
    let client = mock_list_client(consumer_policy_list(
        "billing",
        "pg",
        "Repository",
        "nas",
        true,
    ));
    let req = update_repository_request(
        "billing",
        "nas",
        repository_spec("west"),
        json!({}),
        repository_spec("east"),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "must deny: {:?}", resp.result.message);
    assert!(
        resp.result.message.contains("billing/pg"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn repository_identity_defaults_change_catches_cross_namespace_consumer() {
    // The consumer LIST is cluster-wide: a policy in a DIFFERENT namespace
    // than the edited Repository, referencing it via an explicit
    // `RepositoryRef.namespace` (a documented, supported pattern — see
    // `api::common::RepositoryRef`), must still be caught, not silently
    // missed. This test exercises that end-to-end through `dispatch`; the
    // actual scope guard — proving the underlying LIST request itself
    // never gets namespace-scoped — is the URI-asserting
    // `identity_repo_edit::affected_consumers_lists_cluster_wide`.
    let list_body = json!({
        "items": [{
            "metadata": { "name": "pg", "namespace": "consumer-ns" },
            "spec": {
                "repository": {
                    "kind": "Repository",
                    "name": "shared",
                    "namespace": "repo-ns",
                },
                "sources": [ { "pvc": { "name": "data" } } ]
            },
            "status": { "lastSuccessfulSnapshot": "2026-06-19T00:00:00Z" }
        }]
    });
    let client = mock_list_client(list_body);
    let req = update_repository_request(
        "repo-ns",
        "shared",
        repository_spec("west"),
        json!({}),
        repository_spec("east"),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(!resp.allowed, "must deny: {:?}", resp.result.message);
    assert!(
        resp.result.message.contains("consumer-ns/pg"),
        "{:?}",
        resp.result.message
    );
}

#[tokio::test]
async fn repository_identity_defaults_change_acked_allowed_with_warning() {
    let client = mock_list_client(consumer_policy_list(
        "billing",
        "pg",
        "Repository",
        "nas",
        true,
    ));
    let req = update_repository_request(
        "billing",
        "nas",
        repository_spec("west"),
        json!({ "kopiur.home-operations.com/allow-identity-change": "intentional" }),
        repository_spec("east"),
    );
    let resp = dispatch(&req, Some(&client)).await;
    assert!(
        resp.allowed,
        "acknowledged change must be allowed: {:?}",
        resp.result.message
    );
    let warnings = resp.warnings.unwrap_or_default();
    assert!(
        warnings.iter().any(|w| w.contains("billing/pg")),
        "expected a warning naming the re-identified consumer: {warnings:?}"
    );
}

#[tokio::test]
async fn repository_no_identity_defaults_change_is_allowed_without_warning() {
    // No client at all: the guard must short-circuit before ever asking for one.
    let req = update_repository_request(
        "billing",
        "nas",
        repository_spec("east"),
        json!({}),
        repository_spec("east"),
    );
    let resp = dispatch(&req, None).await;
    assert!(resp.allowed, "{:?}", resp.result.message);
    assert!(
        resp.warnings.is_none(),
        "unchanged identityDefaults must not warn: {:?}",
        resp.warnings
    );
}

#[tokio::test]
async fn repository_identity_defaults_change_without_client_degrades_to_allow() {
    // A real change, but no client to list consumers with — fail open (same
    // posture as the fork/collision guards): a repository apply must not wedge
    // on a webhook that can't reach the API server for a best-effort check.
    let req = update_repository_request(
        "billing",
        "nas",
        repository_spec("west"),
        json!({}),
        repository_spec("east"),
    );
    let resp = dispatch(&req, None).await;
    assert!(
        resp.allowed,
        "no client => degrade to allow: {:?}",
        resp.result.message
    );
}
