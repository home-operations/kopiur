//! Backups and pins behind a kopia server, through the reconciler.

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::consts::REPOSITORY_UID_LABEL;
use crate::test_fixtures::{Writes, policy, recording_context, written_condition};

fn server_spec() -> Value {
    json!({ "backend": { "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } } } } })
}

fn direct_spec() -> Value {
    json!({ "backend": { "s3": { "bucket": "b" } },
            "encryption": { "passwordSecretRef": { "name": "login" } } })
}

fn read_only(mut spec: Value) -> Value {
    spec["mode"] = json!("ReadOnly");
    spec
}

/// `Snapshot billing/b1` of the policy `pg`.
fn run(spec: Value, status: Value) -> Value {
    let mut spec = spec;
    spec["policyRef"] = json!({ "name": "pg" });
    json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
            "metadata": { "name": "b1", "namespace": "billing", "uid": "uid-b1",
                          "finalizers": [crate::consts::SNAPSHOT_CLEANUP_FINALIZER] },
            "spec": spec, "status": status })
}

fn finished(phase: &str, more: Value) -> Value {
    let mut status = json!({ "phase": phase, "timing": { "startTime": "2026-06-01T00:00:00Z" } });
    status
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    status
}

async fn reconcile(snapshot: Value, repository: Value) -> (crate::error::Result<Action>, Writes) {
    let mut config = policy("pg", json!([{ "nfs": { "server": "nas", "path": "/" } }]));
    config.metadata.uid = Some("uid-pg".into());
    let (ctx, writes) = recording_context(vec![
        ("snapshots", snapshot.clone()),
        ("snapshotpolicies", serde_json::to_value(config).unwrap()),
        (
            "repositories",
            json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas" },
                    "spec": repository, "status": { "phase": "Ready" } }),
        ),
        (
            "secrets",
            json!({ "apiVersion": "v1", "kind": "Secret",
                    "metadata": { "name": "login", "namespace": "billing" }, "data": {} }),
        ),
        (
            "namespaces",
            json!({ "apiVersion": "v1", "kind": "Namespace", "metadata": { "name": "billing" } }),
        ),
    ]);
    let snapshot = Arc::new(serde_json::from_value(snapshot).unwrap());
    let result = crate::snapshot::reconcile(snapshot, Arc::new(ctx)).await;
    (result, writes)
}

/// Where the Job and the note of the repository are among the writes.
fn job_and_note(writes: &Writes) -> (Option<usize>, Option<usize>) {
    let writes = writes.lock().unwrap();
    let job = writes
        .iter()
        .position(|(_, path, body)| path.contains("/jobs") && body["kind"] == "Job");
    let note = writes
        .iter()
        .position(|(_, _, body)| body["metadata"]["labels"][REPOSITORY_UID_LABEL] == "uid-nas");
    (job, note)
}

/// Which repository object a backup went to is written on it before the backup starts:
/// afterwards the repository may have been replaced by one of the same name.
#[tokio::test]
async fn a_backup_notes_its_repository_before_it_starts() {
    let (result, writes) = reconcile(run(json!({}), json!({})), server_spec()).await;
    result.expect("the backup starts");
    let (job, note) = job_and_note(&writes);
    assert!(note.is_some() && job.is_some() && note < job, "{writes:?}");

    let (result, writes) = reconcile(run(json!({}), json!({})), direct_spec()).await;
    result.expect("the backup starts");
    let (job, note) = job_and_note(&writes);
    assert!(job.is_some() && note.is_none(), "{writes:?}");
}

/// The mover reports the class, and the condition says who may not do what, and how to
/// allow it.
#[tokio::test]
async fn a_backup_without_access_names_the_commands() {
    let failure = json!({ "failure": { "kopiaErrorClass": "ServerAccessDenied",
        "message": "m", "op": "snapshot", "retryRecommended": false,
        "stderrTail": "error writing policy: access denied" } });
    let snapshot = run(json!({}), finished("Failed", failure));
    let (result, writes) = reconcile(snapshot, server_spec()).await;
    result.expect("a failed backup is an outcome");
    let (status, _, message) = written_condition(&writes, "Ready").expect("a Ready condition");
    assert_eq!(status, "False");
    for part in [
        "kopiur@cluster-a",
        "pg@billing",
        "kopia server acl add --user kopiur@cluster-a --access FULL --target type=snapshot",
        "kopia server acl add --user kopiur@cluster-a --access FULL --target type=policy",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
}

/// kopia itself refuses the pin on read-only direct storage. A server would carry it out.
#[tokio::test]
async fn a_pin_is_not_applied_through_a_read_only_server_repository() {
    let status = || {
        finished(
            "Succeeded",
            json!({ "snapshot": { "kopiaSnapshotID": "k1", "identity": {
                "username": "pg", "hostname": "billing", "sourcePath": "/nfs" } } }),
        )
    };
    let pinned = || run(json!({ "pin": true }), status());
    for (spec, starts) in [
        (server_spec(), true),
        (read_only(direct_spec()), true),
        (read_only(server_spec()), false),
    ] {
        let (result, writes) = reconcile(pinned(), spec.clone()).await;
        result.expect("no error");
        assert_eq!(job_and_note(&writes).0.is_some(), starts, "{spec}");
        if !starts {
            let (status, reason, message) =
                written_condition(&writes, crate::consts::PINNED_CONDITION).expect("a condition");
            assert_eq!(
                (status.as_str(), reason.as_str()),
                ("False", "RepositoryReadOnly")
            );
            assert!(message.contains("spec.mode: ReadWrite"), "{message}");
        }
    }
}
