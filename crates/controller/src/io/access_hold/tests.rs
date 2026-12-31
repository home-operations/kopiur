//! Each reconciler that needs the repository's route reports an unreadable one on
//! the object, though the repository still says it is `Ready`.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::consts::REPOSITORY_ACCESS_INVALID_REASON;
use crate::error::Error;
use crate::test_fixtures::{Writes, policy, recording_context, written_condition};

/// `Repository billing/nas`: direct storage without its password reference.
fn unreadable_repository() -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas" },
        "spec": { "backend": { "s3": { "bucket": "b" } } },
        "status": { "phase": "Ready" },
    })
}

fn objects(under_test: (&'static str, Value)) -> Vec<(&'static str, Value)> {
    let policy = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    vec![
        under_test,
        ("repositories", unreadable_repository()),
        ("snapshotpolicies", serde_json::to_value(policy).unwrap()),
    ]
}

fn assert_held(writes: &Writes, condition: &str) {
    let (status, reason, message) = written_condition(writes, condition)
        .unwrap_or_else(|| panic!("no {condition} condition in {writes:?}"));
    assert_eq!(status, "False");
    assert_eq!(reason, REPOSITORY_ACCESS_INVALID_REASON);
    assert!(message.contains("spec.encryption"), "{message}");
}

fn snapshot(spec: Value, status: Value) -> Value {
    let mut spec = spec;
    spec["policyRef"] = json!({ "name": "pg" });
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
        "metadata": { "name": "run", "namespace": "billing", "uid": "uid-run",
                      "finalizers": ["kopiur.home-operations.com/snapshot-cleanup"] },
        "spec": spec, "status": status,
    })
}

async fn reconcile_snapshot(object: Value) -> (Error, Writes) {
    let (ctx, writes) = recording_context(objects(("snapshots", object.clone())));
    let object = Arc::new(serde_json::from_value(object).unwrap());
    let err = crate::snapshot::reconcile(object, Arc::new(ctx))
        .await
        .expect_err("the repository cannot be used");
    (err, writes)
}

#[tokio::test]
async fn a_backup_reports_it() {
    let (err, writes) = reconcile_snapshot(snapshot(json!({}), json!({}))).await;
    assert!(matches!(err, Error::Route(_)), "{err:?}");
    assert_held(&writes, "Ready");
}

/// The backup itself is fine, so `Ready` is left alone.
#[tokio::test]
async fn a_pin_reports_it_without_touching_ready() {
    let status = json!({
        "phase": "Succeeded",
        "conditions": [{ "type": "Ready", "status": "True", "reason": "SnapshotCreated",
                         "message": "", "lastTransitionTime": "2026-06-19T00:00:00Z" }],
        "snapshot": { "kopiaSnapshotID": "k1", "identity": {
            "username": "pg", "hostname": "billing", "sourcePath": "/pvc/data" } },
    });
    let (err, writes) = reconcile_snapshot(snapshot(json!({ "pin": true }), status)).await;
    assert!(matches!(err, Error::Route(_)), "{err:?}");
    assert_held(&writes, crate::consts::PINNED_CONDITION);
    assert_eq!(written_condition(&writes, "Ready").unwrap().0, "True");
}

/// Adoption and verification run in the same pass, after the repository resolves,
/// so this is the one place they can fail to map a name.
#[tokio::test]
async fn a_policy_reports_it() {
    let (ctx, writes) = recording_context(objects(("jobs", json!({}))));
    let mut policy = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    policy.metadata.finalizers = Some(vec![crate::consts::POLICY_CLEANUP_FINALIZER.into()]);
    let err = crate::snapshot_policy::reconcile(Arc::new(policy), Arc::new(ctx))
        .await
        .expect_err("the repository cannot be used");
    assert!(matches!(err, Error::Route(_)), "{err:?}");
    assert_held(&writes, "Ready");
}

#[tokio::test]
async fn a_restore_reports_it() {
    let restore = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "billing", "uid": "uid-r" },
        "spec": { "source": { "fromPolicy": { "name": "pg" } },
                  "target": { "pvcRef": { "name": "data" } } },
    });
    let (ctx, writes) = recording_context(objects(("restores", restore.clone())));
    let restore = Arc::new(serde_json::from_value(restore).unwrap());
    let err = crate::restore::reconcile(restore, Arc::new(ctx))
        .await
        .expect_err("the repository cannot be used");
    assert!(matches!(err, Error::Route(_)), "{err:?}");
    assert_held(&writes, "Ready");
}

/// The mapping itself cannot fail once a policy pass got this far: every pass
/// refuses a policy without sources first, and the kernel has already checked the
/// names and paths the mapping checks again.
#[tokio::test]
async fn a_policy_without_sources_never_reaches_the_mapping() {
    let (ctx, _) = recording_context(vec![]);
    let err = crate::snapshot_policy::reconcile(Arc::new(policy("pg", json!([]))), Arc::new(ctx))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("at least one source"), "{err}");
}

mod server;
