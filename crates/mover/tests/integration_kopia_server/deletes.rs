//! Batch deletes of snapshots the login owns, may only read, cannot see, or that are gone.

use serde_json::{Value, json};

use crate::kube_api::Refusal;
use crate::server::{Grant, PER_POLICY, Server, Trust, work_spec};

const MISSING: &str = "0123456789abcdef0123456789abcdef";

fn own_snapshot(server: &Server, repository: &Value, path: &str) -> String {
    server.mover_ok(&work_spec(
        json!({ "snapshot": { "sourcePath": server.source() } }),
        repository.clone(),
        ("kopiur", "home", path),
    ));
    let status = &server.kube.last_patch("/snapshots/n/status")["status"];
    status["snapshot"]["kopiaSnapshotID"]
        .as_str()
        .expect("an ID")
        .to_string()
}

fn member(uid: &str, id: &str, (username, hostname, path): (&str, &str, &str)) -> Value {
    json!({ "uid": uid, "snapshotId": id, "anchor": {
        "username": username, "hostname": hostname, "sourcePath": path,
    } })
}

/// Delete two of the login's own snapshots, someone else's and a missing one, twice, and
/// check that exactly someone else's is left and reported.
fn delete_all(server: &Server) {
    let repository = server.repository(Trust::Fingerprint, "Login");
    let theirs = server.snapshot_of_someone_else();
    let first = own_snapshot(server, &repository, "/ns/a/data");
    let second = own_snapshot(server, &repository, "/ns/b/data");
    let spec = work_spec(
        json!({ "snapshotDeleteBatch": { "items": [
            member("1", &first, ("kopiur", "home", "/ns/a/data")),
            member("2", &theirs, ("bob", "home", "/docs")),
            member("3", MISSING, ("kopiur", "home", "/ns/c/data")),
            member("4", &second, ("kopiur", "home", "/ns/b/data")),
        ] } }),
        repository,
        ("kopiur", "home", "/ns/a/data"),
    );
    let refused = json!({ "uid": "2", "snapshotId": theirs, "outcome": "refused" });
    // The second attempt finds the first one's result, like a retried pod does.
    for _ in 0..2 {
        server.mover_fails(&spec);
        assert_eq!(
            server.kube.result(),
            json!({ "members": [
                { "uid": "1", "snapshotId": first, "outcome": "deleted" },
                refused,
                { "uid": "3", "snapshotId": MISSING, "outcome": "gone" },
                { "uid": "4", "snapshotId": second, "outcome": "deleted" },
            ] })
        );
        assert_eq!(
            server.snapshots(),
            [(theirs.clone(), "bob@home:/docs".to_string())]
        );
    }
}

#[test]
fn a_hidden_snapshot_is_reported_as_refused() {
    delete_all(&Server::start(&[]));
}

/// Listed, so it goes into kopia's one batch, and undoes it.
#[test]
fn a_readable_snapshot_does_not_keep_the_others_from_being_deleted() {
    let read = Grant {
        access: "READ",
        target: "type=snapshot",
    };
    delete_all(&Server::start(&[read]));
}

/// A pin gave the snapshot a new ID, and the server hides it. kopia truthfully says that
/// the old one does not exist, which must not be taken for the snapshot.
#[test]
fn a_stale_id_of_a_hidden_snapshot_is_not_gone() {
    let server = Server::start(&[]);
    let theirs = server.snapshot_of_someone_else();
    server.mover_fails(&work_spec(
        json!({ "snapshotDeleteBatch": { "items": [
            member("1", MISSING, ("bob", "home", "/docs")),
        ] } }),
        server.repository(Trust::Fingerprint, "PerPolicy"),
        ("app", "ns", "/data"),
    ));
    assert_eq!(server.kube.result()["members"][0]["outcome"], "hidden");
    assert_eq!(server.snapshots().len(), 1, "{theirs}");
}

/// The batch delete takes one answer for all snapshots of a source. That holds as long as
/// access rules can only select snapshots by what makes up a source.
#[test]
fn access_rules_cannot_tell_the_snapshots_of_a_source_apart() {
    let server = Server::start(&[]);
    for label in ["username", "hostname", "path"] {
        assert!(server.accepts_rule_label(label), "{label}");
    }
    for label in ["tag:app", "pin", "startTime", "id"] {
        assert!(!server.accepts_rule_label(label), "{label}");
    }
}

/// Take the only snapshot of `app@ns:/data`, and return the batch that deletes it.
fn last_snapshot_of_a_policy(server: &Server) -> Value {
    let repository = server.repository(Trust::Fingerprint, "PerPolicy");
    let identity = ("app", "ns", "/data");
    server.mover_ok(&work_spec(
        json!({ "snapshot": { "sourcePath": server.source() } }),
        repository.clone(),
        identity,
    ));
    let status = &server.kube.last_patch("/snapshots/n/status")["status"];
    let id = status["snapshot"]["kopiaSnapshotID"]
        .as_str()
        .expect("an ID");
    work_spec(
        json!({ "snapshotDeleteBatch": { "items": [member("1", id, identity)] } }),
        repository,
        identity,
    )
}

/// Let the Job reach its API server for `writes` writes only, run `batch`, and return
/// what it left behind.
fn run_until(server: &Server, batch: &Value, writes: usize) -> Value {
    server.kube.refuse(Some(Refusal {
        method: "PATCH",
        after: writes,
        times: usize::MAX,
    }));
    server.mover(batch);
    server.kube.refuse(None);
    let left = server.kube.result()["members"][0].clone();
    assert_eq!(left["outcome"], "notAttempted", "{left:#}");
    left
}

/// The Job ends just after its first delete, before it can report it. Nothing of the
/// identity is left to see then, which otherwise looks like an identity that is hidden.
#[test]
fn a_delete_that_was_never_reported_is_found_out_on_the_retry() {
    let server = Server::start(&PER_POLICY);
    let batch = last_snapshot_of_a_policy(&server);
    let id = batch["operation"]["snapshotDeleteBatch"]["items"][0]["snapshotId"].clone();
    let left = run_until(&server, &batch, 2);
    assert_eq!(left["attempted"], json!([id]));
    assert_eq!(server.snapshots(), []);

    server.mover_ok(&batch);
    assert_eq!(server.kube.result()["members"][0]["outcome"], "gone");
}

/// The Job ends just before its first delete. It has to have said what it is about to
/// delete, so it does not delete.
#[test]
fn nothing_is_deleted_without_saying_so_first() {
    let server = Server::start(&PER_POLICY);
    let batch = last_snapshot_of_a_policy(&server);
    let left = run_until(&server, &batch, 1);
    assert_eq!(left.get("attempted"), None, "{left:#}");
    assert_eq!(server.snapshots().len(), 1);

    server.mover_ok(&batch);
    assert_eq!(server.kube.result()["members"][0]["outcome"], "deleted");
    assert_eq!(server.snapshots(), []);
}

/// Going on without the earlier result would overwrite the only record of what it
/// deleted.
#[test]
fn a_retry_does_not_go_on_without_the_earlier_result() {
    let server = Server::start(&PER_POLICY);
    let batch = last_snapshot_of_a_policy(&server);
    server.mover_ok(&batch);
    let reported = server.kube.result();
    assert_eq!(reported["members"][0]["outcome"], "deleted");

    let refuse_reads = |times| {
        server.kube.refuse(Some(Refusal {
            method: "GET",
            after: 0,
            times,
        }));
    };
    refuse_reads(usize::MAX);
    server.mover_fails(&batch);
    assert_eq!(server.kube.result(), reported);

    refuse_reads(2);
    server.mover_ok(&batch);
    assert_eq!(server.kube.result(), reported);
}
