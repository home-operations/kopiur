//! Batch deletes through a kopia server, where a snapshot can be hidden or protected.

use std::sync::Mutex;

use super::server_runs::{FakeServer, kopia_output, server_repository, work_spec};
use super::*;
use kopiur_api::backend::ServerLogin;
use kopiur_kopia::{ServerClient, WriteSession};
use kopiur_mover::batch_delete::{BatchDeleteResult, DeleteOutcome};
use serde_json::{Value, json};

const START: &str = "2026-06-19T05:54:19Z";

/// `app@ns:<path>`, which is not the login's.
fn entry(id: &str, path: &str) -> String {
    format!(
        r#"{{"id":"{id}","source":{{"host":"ns","userName":"app","path":"{path}"}},"startTime":"{START}","endTime":"{START}"}}"#
    )
}

/// The member with UID `u-<id>`, recorded as `user@host:path`.
fn member(id: &str, user: &str, host: &str, path: &str) -> Value {
    json!({ "uid": format!("u-{id}"), "snapshotId": id, "anchor": {
        "username": user, "hostname": host, "sourcePath": path,
    } })
}

fn app(id: &str, path: &str) -> Value {
    member(id, "app", "ns", path)
}

/// A server that lists `listed`. Its deletes work like kopia's: the first ID that starts
/// with `protected` or `missing` fails the whole call.
fn server(listed: &[String]) -> FakeServer {
    FakeServer::new(&format!(
        r#"  "snapshot list"*) echo '[{list}]'; exit 0 ;;
  "snapshot delete"*)
    shift 2
    for id in "$@"; do
      case "$id" in
        protected*) echo "error loading snapshot $id: unable to find manifest entries: access denied" >&2; exit 1 ;;
        missing*) echo "error deleting snapshots by root ID $id: no snapshots matched $id" >&2; exit 1 ;;
      esac
    done
    exit 0 ;;
"#,
        list = listed.join(","),
    ))
}

/// The IDs of each delete kopia was asked for.
fn deletes(kopia: &FakeServer) -> Vec<String> {
    kopia
        .argv()
        .iter()
        .filter_map(|l| l.strip_prefix("snapshot delete "))
        .filter_map(|l| l.split(" --delete").next())
        .map(str::to_string)
        .collect()
}

/// Delete `items`, and return the result with everything published on the way.
async fn delete_after(
    kopia: &FakeServer,
    items: &[Value],
    prior: Option<BatchDeleteResult>,
) -> (BatchDeleteResult, Vec<BatchDeleteResult>) {
    let op: SnapshotDeleteBatchOp = serde_json::from_value(json!({ "items": items })).unwrap();
    let session: ServerClient = WriteSession::assume_connected(&kopia.shim.client());
    let login = ServerLogin::new("kopiur", "home").unwrap();
    let scope = BatchScope::Server {
        login: &login,
        prior,
    };
    let published = Mutex::new(Vec::new());
    let publish = async |result: &BatchDeleteResult, _| {
        published.lock().unwrap().push(result.clone());
        Ok(())
    };
    let result = delete_batch(&session, &op, scope, &publish)
        .await
        .expect("the listing works");
    (result, published.into_inner().unwrap())
}

async fn delete(kopia: &FakeServer, items: &[Value]) -> BatchDeleteResult {
    delete_after(kopia, items, None).await.0
}

fn outcomes(result: &BatchDeleteResult) -> Vec<(&str, DeleteOutcome)> {
    result
        .members
        .iter()
        .map(|m| (m.snapshot_id.as_str(), m.outcome.clone()))
        .collect()
}

/// Both CRs recorded `k1`, but only one can be healed. Released together, the healed
/// one's snapshot would be left behind for good.
#[tokio::test]
async fn members_that_share_an_id_have_their_own_outcomes() {
    let kopia = server(&[entry("protected", "/data")]);
    let mut healed = app("k1", "/data");
    healed["uid"] = json!("healed");
    healed["anchor"]["startTime"] = json!(START);
    let result = delete(&kopia, &[app("k1", "/data"), healed]).await;
    assert_eq!(result.outcome_of("u-k1"), Some(&DeleteOutcome::Gone));
    assert_eq!(result.outcome_of("healed"), Some(&DeleteOutcome::Refused));
}

/// One refused ID undoes kopia's whole batch. Finding it must not take a process for
/// every other one, or a large batch runs into the Job's deadline.
#[tokio::test]
async fn one_protected_snapshot_among_many_is_found_by_halving() {
    let ids: Vec<String> = (0..400)
        .map(|i| {
            if i == 137 {
                "protected".into()
            } else {
                format!("k{i}")
            }
        })
        .collect();
    let path = |id: &String| format!("/{id}");
    let listed: Vec<String> = ids.iter().map(|id| entry(id, &path(id))).collect();
    let items: Vec<Value> = ids.iter().map(|id| app(id, &path(id))).collect();
    let kopia = server(&listed);
    let result = delete(&kopia, &items).await;
    for (id, outcome) in outcomes(&result) {
        let want = match id {
            "protected" => DeleteOutcome::Refused,
            _ => DeleteOutcome::Deleted,
        };
        assert_eq!(outcome, want, "{id}");
    }
    let calls = deletes(&kopia).len();
    assert!(calls <= 20, "{calls} calls for 400 snapshots");
    let err = result.verdict().expect_err("a snapshot is left");
    assert_eq!(err.kopia_class(), KopiaErrorClass::ServerAccessDenied);
    assert!(
        err.to_string().contains("refused 1, which still exist"),
        "{err}"
    );
}

/// The rules cannot tell the snapshots of one source apart, so one answer is enough.
#[tokio::test]
async fn a_protected_source_costs_one_call() {
    let ids: Vec<String> = (0..300).map(|i| format!("protected{i}")).collect();
    let mut listed: Vec<String> = ids.iter().map(|id| entry(id, "/data")).collect();
    listed.push(entry("free", "/other"));
    let mut items: Vec<Value> = ids.iter().map(|id| app(id, "/data")).collect();
    items.push(app("free", "/other"));
    let kopia = server(&listed);
    let result = delete(&kopia, &items).await;
    assert_eq!(result.outcome_of("u-free"), Some(&DeleteOutcome::Deleted));
    assert_eq!(
        result.outcome_of("u-protected299"),
        Some(&DeleteOutcome::Refused)
    );
    let calls = deletes(&kopia).len();
    assert_eq!(calls, 3, "everything, then each of the two sources");
}

/// An ID that was listed and is missing a moment later was deleted by someone else, or
/// another client pinned the snapshot and gave it a new one. Only a new listing can tell,
/// so the next attempt decides. The login's own snapshots cannot be hidden from it.
#[tokio::test]
async fn a_snapshot_that_vanishes_meanwhile_is_left_to_the_next_attempt() {
    let ids = ["a", "missing", "b"];
    let kopia = server(&ids.map(|id| entry(id, "/data")));
    let items = ids.map(|id| app(id, "/data"));
    let result = delete(&kopia, &items).await;
    let undecided = DeleteOutcome::Failed {
        class: "Unknown".into(),
    };
    assert_eq!(
        outcomes(&result),
        [
            ("a", DeleteOutcome::Deleted),
            ("missing", undecided),
            ("b", DeleteOutcome::Deleted),
        ]
    );
    result.verdict().expect_err("the Job has to try again");

    // The next listing still shows the source, without it.
    let kopia = server(&[entry("newer", "/data")]);
    let (result, _) = delete_after(&kopia, &items, Some(result)).await;
    assert_eq!(result.outcome_of("u-missing"), Some(&DeleteOutcome::Gone));
    assert!(result.verdict().is_ok());
}

/// "Not listed" is only "gone" where the login would see it.
#[tokio::test]
async fn an_unlisted_snapshot_is_gone_only_where_the_login_can_see() {
    let kopia = server(&[entry("other", "/visible")]);
    let result = delete(
        &kopia,
        &[
            // The listing shows its source.
            app("k1", "/visible"),
            // The login's own, which kopia says does not exist.
            member("missing-own", "kopiur", "home", "/ns/app/data"),
            // The server says it is there.
            app("protected", "/secret"),
            app("k2", "/secret"),
            // "Missing", but a pin may have given it an ID that is hidden.
            app("missing-stale", "/hidden"),
            app("k3", "/hidden"),
        ],
    )
    .await;
    assert_eq!(
        outcomes(&result),
        [
            ("k1", DeleteOutcome::Gone),
            ("missing-own", DeleteOutcome::Gone),
            ("protected", DeleteOutcome::Refused),
            ("k2", DeleteOutcome::Hidden),
            ("missing-stale", DeleteOutcome::Hidden),
            ("k3", DeleteOutcome::Hidden),
        ]
    );
    // One question for each source the login does not see.
    let mut asked = deletes(&kopia);
    asked.sort();
    assert_eq!(asked, ["missing-own", "missing-stale", "protected"]);
    let message = result.verdict().unwrap_err().to_string();
    assert!(message.contains("nothing of 3 more"), "{message}");
}

/// Without a recorded identity there is nothing to judge by.
#[tokio::test]
async fn an_unlisted_snapshot_of_an_unknown_identity_is_not_gone() {
    let kopia = server(&[]);
    let result = delete(&kopia, &[json!({ "snapshotId": "missing" })]).await;
    assert_eq!(outcomes(&result), [("missing", DeleteOutcome::Hidden)]);
}

/// A login that stopped working, or a server that went away, says nothing about any
/// snapshot, and asking again for each would only take the time of the next run.
#[tokio::test]
async fn losing_the_server_ends_the_run() {
    for (stderr, class) in [
        (
            kopia_output!("open_wrong_password.txt"),
            "ServerAccessDenied",
        ),
        (
            kopia_output!("open_changed_certificate.txt"),
            "ServerCertificateUntrusted",
        ),
        (
            kopia_output!("open_server_stopped.txt"),
            "RepositoryUnavailable",
        ),
    ] {
        let list = [entry("a", "/a"), entry("b", "/b")].join(",");
        let kopia = FakeServer::new(&format!(
            "  \"snapshot list\"*) echo '[{list}]'; exit 0 ;;\n{}",
            FakeServer::failing("snapshot delete", stderr)
        ));
        let items = [app("a", "/a"), app("b", "/b"), app("unlisted", "/c")];
        let result = delete(&kopia, &items).await;
        for (id, outcome) in outcomes(&result) {
            let class = class.to_string();
            assert_eq!(outcome, DeleteOutcome::Failed { class }, "{id}");
        }
        assert_eq!(deletes(&kopia), ["a b"]);
        assert!(matches!(
            result.verdict(),
            Err(MoverError::BatchDeleteIncomplete {
                failed: 3,
                total: 3
            })
        ));
    }
}

/// The Job can be killed at any moment. What it had done must be known, and what it had
/// not must not look done.
#[tokio::test]
async fn what_is_settled_is_published_on_the_way() {
    let kopia = server(&[entry("a", "/a"), entry("protected", "/b")]);
    let items = [
        app("a", "/a"),
        app("protected", "/b"),
        app("protected2", "/c"),
    ];
    let (result, published) = delete_after(&kopia, &items, None).await;
    let of = |r: &BatchDeleteResult| {
        r.members
            .iter()
            .map(|m| m.outcome.clone())
            .collect::<Vec<_>>()
    };
    let none = DeleteOutcome::NotAttempted;
    assert_eq!(
        of(&published[0]),
        [none.clone(), none.clone(), none.clone()]
    );
    // Said before the next delete starts.
    let one = [DeleteOutcome::Deleted, none.clone(), none];
    assert!(published.iter().any(|r| of(r) == one), "{published:#?}");
    assert_eq!(published.last(), Some(&result));
    assert!(matches!(
        published[0].verdict(),
        Err(MoverError::BatchDeleteIncomplete {
            failed: 3,
            total: 3
        })
    ));
}

/// A second attempt spends its time on what is left.
#[tokio::test]
async fn a_retry_does_not_ask_again_about_deleted_snapshots() {
    let items: Vec<Value> = (0..50)
        .map(|i| app(&format!("missing{i}"), "/data"))
        .collect();

    // The login still sees another snapshot of the source.
    let kopia = server(&[entry("newer", "/data")]);
    let result = delete(&kopia, &items).await;
    assert!(result.verdict().is_ok(), "{result:?}");
    assert_eq!(deletes(&kopia), Vec::<String>::new());

    // It sees none any more, but the first attempt had deleted them.
    let prior = BatchDeleteResult {
        members: result
            .members
            .iter()
            .cloned()
            .map(|mut m| {
                m.outcome = DeleteOutcome::Deleted;
                m
            })
            .collect(),
    };
    let kopia = server(&[]);
    let (result, _) = delete_after(&kopia, &items, Some(prior.clone())).await;
    assert_eq!(result, prior);
    assert_eq!(deletes(&kopia), Vec::<String>::new());
}

/// Direct storage lists everything, so an absent member needs no process, as before.
#[tokio::test]
async fn direct_storage_trusts_its_listing() {
    let kopia = server(&[entry("a", "/a")]);
    let op =
        serde_json::from_value(json!({ "items": [app("a", "/a"), app("gone", "/b")] })).unwrap();
    let result = delete_batch(
        &kopia.shim.session(),
        &op,
        BatchScope::Storage,
        &async |_, _| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(
        outcomes(&result),
        [("a", DeleteOutcome::Deleted), ("gone", DeleteOutcome::Gone)]
    );
    assert_eq!(deletes(&kopia), ["a"]);
}

/// The single delete reports a refusal as an error, so its `Snapshot` keeps the finalizer.
#[tokio::test]
async fn a_refused_single_delete_fails_the_run() {
    let kopia = server(&[]);
    let operation = json!({ "snapshotDelete": { "snapshotId": "protected" } });
    let (update, outcome) = kopia.run(&work_spec(operation, server_repository())).await;
    outcome.expect_err("refused");
    assert_eq!(
        update.failure.expect("reported").kopia_error_class,
        "ServerAccessDenied"
    );
}

/// A run that cannot report what it deletes would leave nobody able to tell afterwards.
#[tokio::test]
async fn nothing_is_deleted_when_the_first_report_fails() {
    let kopia = server(&[entry("a", "/a")]);
    let op = serde_json::from_value(json!({ "items": [app("a", "/a")] })).unwrap();
    let session: ServerClient = WriteSession::assume_connected(&kopia.shim.client());
    let login = ServerLogin::new("kopiur", "home").unwrap();
    let scope = BatchScope::Server {
        login: &login,
        prior: None,
    };
    let refuse = async |_: &BatchDeleteResult, _| {
        Err(MoverError::StreamExecFailed {
            detail: "refused".into(),
        })
    };
    delete_batch(&session, &op, scope, &refuse)
        .await
        .expect_err("the report failed");
    assert_eq!(deletes(&kopia), Vec::<String>::new());
}

/// An earlier attempt's result for one member, `stale`, whose outcome is not known.
fn unfinished(extra: Value) -> BatchDeleteResult {
    let mut member = json!({
        "uid": "u-stale", "snapshotId": "stale", "outcome": "notAttempted",
    });
    member
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(json!({ "members": [member] })).unwrap()
}

/// An earlier attempt ended without saying what became of the member. Its ID is missing
/// now and nothing of its source is listed. The attempt may have deleted it, or another
/// client pinned the snapshot, which gave it a new ID, and the access rules hide it. That
/// a mover had listed the ID, or had started to delete it, does not tell the two apart.
#[tokio::test]
async fn a_missing_id_of_an_unseen_source_is_never_taken_for_deleted() {
    for extra in [
        json!({}),
        json!({ "listed": ["missing-live"] }),
        json!({ "attempted": ["missing-live"] }),
    ] {
        let mut prior = unfinished(extra.clone());
        prior.members[0].snapshot_id = "missing-recorded".into();
        let mut item = app("stale", "/data");
        item["snapshotId"] = json!("missing-recorded");
        let kopia = server(&[]);
        let (result, _) = delete_after(&kopia, &[item], Some(prior)).await;
        assert_eq!(
            result.outcome_of("u-stale"),
            Some(&DeleteOutcome::Hidden),
            "{extra}"
        );
    }
}
