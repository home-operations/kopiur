//! What a run says when the kopia server may be hiding a snapshot rather than have none.

use super::server_runs::{FakeServer, server_repository, work_spec};
use super::*;
use serde_json::{Value, json};

const MAY_BE_HIDDEN: &str = "hides it";

async fn run(kopia: &FakeServer, operation: Value) -> (StatusUpdate, Result<()>) {
    kopia.run(&work_spec(operation, server_repository())).await
}

#[tokio::test]
async fn a_restore_that_finds_nothing_does_not_call_it_gone() {
    let kopia = FakeServer::new(&FakeServer::failing(
        "snapshot restore",
        "unable to find snapshot k1",
    ));
    let by_id = json!({ "restore": {
        "source": { "snapshot": "k1" }, "targetPath": "/t",
        "anchor": { "sourcePath": "/data", "startTime": "2026-06-19T05:54:19Z" },
    } });
    let latest = json!({ "restore": {
        "source": { "resolve": {
            "username": "app", "hostname": "ns", "sourcePath": "/data", "onMissing": "Fail",
        } },
        "targetPath": "/t",
    } });
    for operation in [by_id, latest] {
        let message = run(&kopia, operation).await.1.unwrap_err().to_string();
        assert!(message.contains(MAY_BE_HIDDEN), "{message}");
        assert_eq!(kopiur_api::message_shape_issue(&message), None, "{message}");
    }
}

/// The controller recognizes this outcome by how it begins.
#[test]
fn both_no_snapshot_messages_begin_alike() {
    let identity = || "app@ns:/data".to_string();
    for err in [
        RestoreError::RestoreNoSnapshot {
            identity: identity(),
        },
        RestoreError::RestoreNoVisibleSnapshot {
            identity: identity(),
        },
    ] {
        let message = err.to_string();
        assert!(
            message.starts_with("no snapshot matched the restore source (app@ns:/data)"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_verification_that_finds_nothing_mentions_access() {
    use crate::flow::verify::run_quick_tier;
    let kopia = FakeServer::new("");
    let spec = work_spec(
        json!({ "verify": { "tier": { "quick": {} } } }),
        server_repository(),
    );
    let session: kopiur_kopia::ServerReadClient =
        kopiur_kopia::ReadSession::assume_connected(&kopia.shim.client());
    let Err(failure) = run_quick_tier(&session, &spec, &Default::default()).await else {
        panic!("nothing was verified")
    };
    let message = failure.condition_message();
    assert!(message.contains(MAY_BE_HIDDEN), "{message}");
}

/// The recorded ID is the old one now. A delete by it finds nothing, so this must not
/// only be in the pod's log.
#[tokio::test]
async fn a_pin_whose_new_id_is_hidden_says_so_in_the_status() {
    let kopia = FakeServer::new("");
    let operation = json!({ "snapshotPin": {
        "snapshotId": "k1", "pin": true, "anchor": { "sourcePath": "/data" },
    } });
    let (update, outcome) = run(&kopia, operation).await;
    outcome.expect("the pin itself worked");
    assert_eq!(update.phase.as_deref(), Some("Succeeded"));
    assert_eq!(update.snapshot, None);
    let log = update.log_tail.expect("a log tail");
    assert!(
        log.contains("new id could not be found") && log.contains("(k1)"),
        "{log}"
    );
}
