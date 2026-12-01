use super::*;
use serde_json::json;

mod admission_extras;
mod assessable_sources;
mod config_label;
mod policy_identity_fork;
mod repository_backend;
mod repository_identity_defaults;
mod repository_seed;
mod restore_from_policy;
mod run_annotation;
mod snapshot_create;
mod snapshot_replication;

// --- issue #677: a referent that does not exist yet is ADMITTED -------------

/// Tests for the "NotFound ⇒ admit" contract (issue #677): every referent
/// lookup the webhook makes must admit a reference whose target is absent
/// (GitOps apply order, `--dry-run=server`), while a genuine API failure on
/// the fail-closed tenancy gate still denies.
mod missing_referents;

/// Build a CREATE `AdmissionRequest` for the given kind/spec, the way the API
/// server would. No cluster needed — Repository/ClusterRepository validation is
/// pure, and `dispatch` only touches a `Client` for the tenancy-gated kinds.
fn admission_request(kind: &str, spec: Value) -> AdmissionRequest<DynamicObject> {
    let review = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": "test-uid",
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": kind },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "repositories" },
            "name": "repo",
            "namespace": "kopiur-system",
            "operation": "CREATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": kind,
                "metadata": { "name": "repo", "namespace": "kopiur-system" },
                "spec": spec,
            }
        }
    });
    let review: kube::core::admission::AdmissionReview<DynamicObject> =
        serde_json::from_value(review).unwrap();
    review.try_into().unwrap()
}

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A `Client` whose every request returns the same canned JSON body. These
/// tests only ever trigger the guard's single cluster-wide `SnapshotPolicy`
/// LIST, so no method/path branching is needed — a hermetic, no-cluster
/// stand-in for `Api::list`, mirroring `kopiur-controller::leader`'s
/// `tower::service_fn` mock-client pattern.
fn mock_list_client(list_body: Value) -> Client {
    let svc = tower::service_fn(move |_req: http::Request<kube::client::Body>| {
        let body = list_body.clone();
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

/// A `Client` that routes by URI-path substring: the first route whose
/// fragment the request path contains wins; anything unmatched gets an
/// empty list body. Extends `mock_list_client` for checks that must serve
/// DIFFERENT objects per request (two repositories + a policy LIST).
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

/// Build an UPDATE `AdmissionRequest` for a `SnapshotPolicy`, with the new object
/// (spec + annotations) and the `oldObject` (spec + status) as the API server sends
/// them. Used by the fork-on-edit guard tests.
fn update_policy_request(
    new_spec: Value,
    new_annotations: Value,
    old_spec: Value,
    old_status: Value,
) -> AdmissionRequest<DynamicObject> {
    let review = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": "test-uid",
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": "SnapshotPolicy" },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "snapshotpolicies" },
            "name": "pg",
            "namespace": "billing",
            "operation": "UPDATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "SnapshotPolicy",
                "metadata": { "name": "pg", "namespace": "billing", "annotations": new_annotations },
                "spec": new_spec,
            },
            "oldObject": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "SnapshotPolicy",
                "metadata": { "name": "pg", "namespace": "billing" },
                "spec": old_spec,
                "status": old_status,
            }
        }
    });
    let review: kube::core::admission::AdmissionReview<DynamicObject> =
        serde_json::from_value(review).unwrap();
    review.try_into().unwrap()
}

/// A stored MULTI-repository `SnapshotPolicy` object body, as a policy GET
/// returns it (repos `a` (Repository) + `b` (ClusterRepository), one PVC
/// source, in the Snapshot's own `billing` namespace).
fn multi_repo_policy_body() -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "billing" },
        "spec": {
            "repositories": [
                { "kind": "Repository", "name": "a" },
                { "kind": "ClusterRepository", "name": "b" },
            ],
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    })
}

fn from_policy_restore(repository: Option<Value>) -> Value {
    let mut spec = json!({
        "source": { "fromPolicy": { "name": "nightly" } },
        "target": { "pvcRef": { "name": "out" } },
    });
    if let Some(repo) = repository {
        spec["repository"] = repo;
    }
    spec
}

/// A `Repository`/`ClusterRepository` spec carrying `spec.seed`.
fn repo_spec_with_seed(seed: Value) -> Value {
    json!({
        "backend": { "s3": { "bucket": "live", "endpoint": "s3.local" } },
        "encryption": { "passwordSecretRef": { "name": "creds" } },
        "seed": seed,
    })
}

/// A CREATE `AdmissionRequest` for a `Restore` in `billing` with the given
/// spec.
fn restore_create_request(spec: Value) -> AdmissionRequest<DynamicObject> {
    let review = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": "test-uid",
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": "Restore" },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "restores" },
            "name": "r1",
            "namespace": "billing",
            "operation": "CREATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": "r1", "namespace": "billing" },
                "spec": spec,
            }
        }
    });
    let review: kube::core::admission::AdmissionReview<DynamicObject> =
        serde_json::from_value(review).unwrap();
    review.try_into().unwrap()
}

/// A CREATE `AdmissionRequest` for a `Snapshot` with the given labels+spec,
/// the way the API server sends it.
fn snapshot_create_request(labels: Value, spec: Value) -> AdmissionRequest<DynamicObject> {
    let review = json!({
        "apiVersion": "admission.k8s.io/v1",
        "kind": "AdmissionReview",
        "request": {
            "uid": "test-uid",
            "kind": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "kind": "Snapshot" },
            "resource": { "group": "kopiur.home-operations.com", "version": "v1alpha1", "resource": "snapshots" },
            "name": "copy-1",
            "namespace": "billing",
            "operation": "CREATE",
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Snapshot",
                "metadata": { "name": "copy-1", "namespace": "billing", "labels": labels },
                "spec": spec,
            }
        }
    });
    let review: kube::core::admission::AdmissionReview<DynamicObject> =
        serde_json::from_value(review).unwrap();
    review.try_into().unwrap()
}

/// A minimal valid `SnapshotReplication` spec between two namespaced
/// Repositories (`src` → `dst`), with optional overrides merged on top.
fn snapshot_replication_spec(overrides: Value) -> Value {
    let mut spec = json!({
        "sourceRef": { "kind": "Repository", "name": "src" },
        "destinationRef": { "kind": "Repository", "name": "dst" },
        "schedule": { "cron": "0 6 * * *" },
    });
    if let (Some(base), Some(extra)) = (spec.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    spec
}
