use super::replication::{
    REPOSITORY_REPLICATION_RUN_COMMAND, SNAPSHOT_REPLICATION_RUN_COMMAND,
    refuse_malformed_run_annotation,
};
use super::snapshot::{assessable_sources, backup_origin, config_label_op, config_label_stamp};
use super::*;
use crate::error::AdmissionError;
use crate::test_support::Review;
use api::common::PolicyRef;
use api::error::ValidationError;
use api::snapshot::{Origin, SnapshotSpec};
use json_patch::{AddOperation, PatchOperation};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;

mod admission_extras;
mod assessable_sources;
mod config_label;
mod policy_identity_fork;
mod recorded_names;
mod repointed_policy;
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
mod kopia_server;
mod missing_referents;

/// Build a CREATE `AdmissionRequest` for the given kind/spec, the way the API
/// server would. No cluster needed — Repository/ClusterRepository validation is
/// pure, and `dispatch` only touches a `Client` for the tenancy-gated kinds.
fn admission_request(kind: &str, spec: Value) -> AdmissionRequest<DynamicObject> {
    Review::create(kind, "repo", Some("kopiur-system"), spec).request()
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
    kopiur_testkit::json_client(list_body, "test-ns")
}

/// A `Client` that routes by URI-path substring: the first route whose
/// fragment the request path contains wins; anything unmatched gets an
/// empty list body. Extends `mock_list_client` for checks that must serve
/// DIFFERENT objects per request (two repositories + a policy LIST).
fn mock_path_client(routes: Vec<(&'static str, Value)>) -> Client {
    kopiur_testkit::path_client(routes, "test-ns")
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
    Review::update("SnapshotPolicy", "pg", Some("billing"), new_spec, old_spec)
        .resource("snapshotpolicies")
        .annotations(new_annotations)
        .old_status(old_status)
        .request()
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
    Review::create("Restore", "r1", Some("billing"), spec)
        .resource("restores")
        .request()
}

/// A CREATE `AdmissionRequest` for a `Snapshot` with the given labels+spec,
/// the way the API server sends it.
fn snapshot_create_request(labels: Value, spec: Value) -> AdmissionRequest<DynamicObject> {
    Review::create("Snapshot", "copy-1", Some("billing"), spec)
        .resource("snapshots")
        .labels(labels)
        .request()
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
