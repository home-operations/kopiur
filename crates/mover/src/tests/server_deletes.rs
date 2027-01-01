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

/// An ID removed since the listing undoes the bulk call as well, and is no refusal.
#[tokio::test]
async fn a_snapshot_that_vanishes_meanwhile_is_gone() {
    let ids = ["a", "missing", "b"];
    let kopia = server(&ids.map(|id| entry(id, "/data")));
    let result = delete(&kopia, &ids.map(|id| app(id, "/data"))).await;
    assert_eq!(
        outcomes(&result),
        [
            ("a", DeleteOutcome::Deleted),
            ("missing", DeleteOutcome::Gone),
            ("b", DeleteOutcome::Deleted),
        ]
    );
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
    // Announced with the next delete.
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

/// The report that says what is about to be deleted has to be there before anything is.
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

/// The first attempt ended before it deleted anything. Since then another client pinned
/// the snapshot, which gave it a new ID, and the server's rules hide it. Having been
/// listed once says nothing about that.
#[tokio::test]
async fn an_id_that_was_only_listed_before_is_not_taken_for_deleted() {
    for prior in [
        unfinished(json!({})),
        // What a mover reported before attempts were recorded.
        unfinished(json!({ "listed": ["missing-live"] })),
    ] {
        let kopia = server(&[]);
        let mut item = app("stale", "/data");
        item["snapshotId"] = json!("missing-recorded");
        let mut prior = prior;
        prior.members[0].snapshot_id = "missing-recorded".into();
        let (result, _) = delete_after(&kopia, &[item], Some(prior)).await;
        assert_eq!(result.outcome_of("u-stale"), Some(&DeleteOutcome::Hidden));
    }
}

/// The first attempt ended somewhere in its first delete, of a snapshot it had healed the
/// ID of. The second sees nothing of that source any more.
#[tokio::test]
async fn an_id_whose_delete_was_started_and_is_missing_now_was_deleted() {
    let mut healed = app("stale", "/data");
    healed["anchor"]["startTime"] = json!(START);
    let items = [healed, app("never-listed", "/data")];
    let kopia = server(&[entry("live", "/data")]);
    let (result, published) = delete_after(&kopia, &items[..1], None).await;
    let attempted = |r: &BatchDeleteResult| r.members[0].attempted.clone();
    assert!(attempted(&published[0]).is_empty(), "nothing started yet");
    assert_eq!(published[1].members[0].outcome, DeleteOutcome::NotAttempted);
    assert_eq!(attempted(&published[1]), ["live"]);
    assert!(attempted(&result).is_empty(), "settled");

    let prior = unfinished(json!({ "attempted": ["missing-live"] }));
    let kopia = server(&[]);
    let (result, published) = delete_after(&kopia, &items, Some(prior)).await;
    assert_eq!(result.outcome_of("u-stale"), Some(&DeleteOutcome::Gone));
    // Said again, in case this attempt ends early too.
    assert_eq!(attempted(&published[0]), ["missing-live"]);
}

/// kopia said no, so nothing was deleted. Left as started, a snapshot that is hidden
/// later would be taken for deleted.
#[tokio::test]
async fn a_refused_delete_does_not_count_as_started() {
    let kopia = server(&[entry("protected", "/a"), entry("b", "/b")]);
    let items = [app("protected", "/a"), app("b", "/b")];
    let (_, published) = delete_after(&kopia, &items, None).await;
    // Everything was started at once, then each alone.
    let attempted: Vec<Vec<&str>> = published
        .iter()
        .map(|r| {
            r.members
                .iter()
                .flat_map(|m| m.attempted.iter().map(String::as_str))
                .collect()
        })
        .collect();
    assert_eq!(
        attempted[..4],
        [vec![], vec!["protected", "b"], vec!["protected"], vec!["b"]]
    );
    assert!(attempted[4..].iter().all(Vec::is_empty), "{attempted:?}");
}

/// A member that needs two deletes is not done when only one of them was started.
#[tokio::test]
async fn a_member_counts_as_started_with_its_last_delete() {
    let mut both = app("recorded", "/a");
    both["anchor"]["startTime"] = json!(START);
    both["anchor"]["sourcePath"] = json!("/b");
    let mut items = vec![both];
    // Fills the first call, so that the two IDs go into different ones.
    let filler: Vec<String> = (0..499).map(|i| format!("k{i}")).collect();
    items.extend(filler.iter().map(|id| app(id, "/a")));
    let mut listed: Vec<String> = filler.iter().map(|id| entry(id, "/a")).collect();
    listed.push(entry("recorded", "/a"));
    listed.push(entry("live", "/b"));
    let kopia = server(&listed);
    let (_, published) = delete_after(&kopia, &items, None).await;
    assert_eq!(deletes(&kopia).len(), 2);
    assert!(published[1].members[0].attempted.is_empty(), "one of two");
    assert_eq!(
        published[2].members[0].attempted,
        ["live"],
        "the other is deleted"
    );
}
