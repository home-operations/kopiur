//! What a restore run leaves in `Restore.status` about itself: when it ran,
//! success or failure, and the repository it read.

use super::*;
use kopiur_mover::status::StatusUpdate;
use kopiur_mover::workspec::MoverWorkSpec;

/// A kopia that connects unless `connect_ok` is false, lists one snapshot
/// `good`, restores `good` and fails to restore anything else.
fn kopia(connect_ok: bool) -> Shim {
    let connect = if connect_ok { 0 } else { 1 };
    shim(&format!(
        r#"#!/bin/sh
case "$*" in
  "repository connect"*) echo "dial tcp: connection refused" 1>&2; exit {connect} ;;
  "snapshot list"*)
    echo '[{{"id":"good","source":{{"host":"prod","userName":"mydb","path":"/pvc/db"}},"startTime":"{HEAL_START}","endTime":"{HEAL_START}"}}]'
    exit 0 ;;
  *good*) exit 0 ;;
  *) echo "write /data: no space left on device" 1>&2; exit 1 ;;
esac
"#,
        HEAL_START = restore_selection::HEAL_START,
    ))
}

fn work_spec(operation: serde_json::Value) -> MoverWorkSpec {
    serde_json::from_value(serde_json::json!({
        "version": 2,
        "operation": operation,
        "identity": { "username": "restore", "hostname": "media", "sourcePath": "/data" },
        "repository": { "filesystem": { "path": "/repo" } },
        "targetRef": {
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
            "name": "app", "namespace": "media",
        },
    }))
    .expect("a restore work spec decodes")
}

fn restore_of(source: serde_json::Value, repository: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "restore": {
        "source": source, "targetPath": "/data", "repository": repository,
    } })
}

fn nas() -> serde_json::Value {
    serde_json::json!({ "kind": "Repository", "name": "nas", "namespace": "media" })
}

/// Run `operation` to its terminal update.
async fn run(connect_ok: bool, operation: serde_json::Value) -> (StatusUpdate, bool) {
    let spec = work_spec(operation);
    let reporter = StatusReporter::log_only(spec.target_ref.clone());
    let connect = ConnectSpec::Filesystem {
        path: "/repo".into(),
    };
    let access = RepositoryAccess::ReadOnly;
    let kopia = kopia(connect_ok);
    let (update, outcome) =
        run_to_terminal(&kopia.client(), &spec, Ok(connect), access, &reporter).await;
    (update, outcome.is_ok())
}

/// `status.timing` as PATCHed, checked to be the two CRD fields in order.
fn assert_timed(update: &StatusUpdate, before: chrono::DateTime<chrono::Utc>) {
    let body = update.as_patch_body();
    let timing = body["status"]["timing"]
        .as_object()
        .unwrap_or_else(|| panic!("no timing in {body}"));
    let keys: Vec<&String> = timing.keys().collect();
    assert_eq!(keys, ["endTime", "startTime"], "the CRD has no other field");
    let at = |key: &str| -> chrono::DateTime<chrono::Utc> {
        timing[key].as_str().unwrap().parse().expect("RFC3339")
    };
    assert!(at("startTime") >= before);
    assert!(at("endTime") >= at("startTime"));
    assert_eq!(at("endTime"), update.observed_at);
}

#[tokio::test]
async fn a_completed_restore_records_when_it_ran() {
    let before = chrono::Utc::now();
    let op = restore_of(serde_json::json!({ "snapshot": "good" }), nas());
    let (update, ok) = run(true, op).await;
    assert!(ok);
    assert_timed(&update, before);
}

/// A run that failed still ran: while restoring, and while connecting.
#[tokio::test]
async fn a_failed_restore_records_when_it_ran() {
    for connect_ok in [true, false] {
        let before = chrono::Utc::now();
        let op = restore_of(serde_json::json!({ "snapshot": "bad" }), nas());
        let (update, ok) = run(connect_ok, op).await;
        assert!(!ok);
        assert_eq!(update.phase.as_deref(), Some("Failed"));
        assert!(update.failure.is_some());
        assert_timed(&update, before);
        assert!(
            update.resolved.is_none(),
            "a failure says nothing about the source"
        );
    }
}

/// Only a restore's run is timed here. A `Snapshot`'s timing comes from its
/// kopia manifest, and the other operations must not touch their CR's.
#[tokio::test]
async fn another_operation_records_no_timing_of_its_own() {
    let op = serde_json::json!({ "snapshotDelete": { "snapshotId": "good" } });
    let (update, ok) = run(true, op).await;
    assert!(ok);
    assert_eq!(update.timing, None);
    let op = serde_json::json!({ "snapshot": { "sourcePath": "/data" } });
    let (update, ok) = run(true, op).await;
    assert!(!ok);
    assert_eq!(update.timing, None);
}

/// The repository recorded is the one the mover read, whoever pinned the
/// snapshot: a controller pin made before the source's repository changed must
/// not name the wrong one.
#[tokio::test]
async fn a_restore_records_the_repository_it_read() {
    let selector = serde_json::json!({ "resolve": {
        "username": "mydb", "hostname": "prod", "sourcePath": "/pvc/db",
        "offset": 0, "onMissing": "Fail",
    } });
    for source in [serde_json::json!({ "snapshot": "good" }), selector] {
        let (update, ok) = run(true, restore_of(source.clone(), nas())).await;
        assert!(ok, "{source}");
        let body = update.as_patch_body();
        assert_eq!(body["status"]["resolved"]["repository"], nas(), "{source}");
    }

    // A merge patch keeps what it does not mention, so a cluster-scoped
    // repository has to clear the namespace a stale pin left behind.
    let shared = serde_json::json!({ "kind": "ClusterRepository", "name": "shared" });
    let (update, _) = run(
        true,
        restore_of(serde_json::json!({ "snapshot": "good" }), shared),
    )
    .await;
    let repository = &update.as_patch_body()["status"]["resolved"]["repository"];
    assert_eq!(repository["name"], "shared");
    assert_eq!(repository.get("namespace"), Some(&serde_json::Value::Null));

    // A controller older than the field sends none: its pin is left alone.
    let (update, _) = run(
        true,
        restore_of(
            serde_json::json!({ "snapshot": "good" }),
            serde_json::Value::Null,
        ),
    )
    .await;
    assert!(update.resolved.is_none());
}

/// Credentials that cannot be written stop the run before it connects. That is
/// reported like any other failure, not left to the pod log.
#[tokio::test]
async fn a_restore_that_cannot_prepare_its_credentials_reports_the_failure() {
    let spec = work_spec(restore_of(serde_json::json!({ "snapshot": "good" }), nas()));
    let reporter = StatusReporter::log_only(spec.target_ref.clone());
    let refused = MoverError::from(kopiur_mover::error::SpecError::WorkSpecPathMissing);
    let words = refused.to_string();
    let kopia = kopia(true);
    let before = chrono::Utc::now();
    let (update, outcome) = run_to_terminal(
        &kopia.client(),
        &spec,
        Err(refused),
        RepositoryAccess::ReadOnly,
        &reporter,
    )
    .await;
    assert_eq!(outcome.unwrap_err().to_string(), words);
    assert_eq!(update.phase.as_deref(), Some("Failed"));
    assert!(update.failure.as_ref().unwrap().message.contains(&words));
    assert_timed(&update, before);
}
