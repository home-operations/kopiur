//! A snapshot from its creation to its deletion, every step its own mover run.

use serde_json::{Value, json};

use crate::server::{Grant, PER_POLICY, Server, Trust, work_spec};

/// Every operation of the mover that works through a server, on one snapshot recorded
/// under `identity`.
fn live(server: &Server, repository: &Value, identity: (&str, &str, &str)) {
    let run = |operation: Value| work_spec(operation, repository.clone(), identity);
    let source = server.source();
    let (username, hostname, path) = identity;
    let status = || server.kube.last_patch("/snapshots/n/status")["status"].clone();
    let restored = |target: &str, file: &str| {
        std::fs::read_to_string(std::path::Path::new(target).join(file)).ok()
    };

    server.mover_ok(&run(json!({ "snapshot": {
        "sourcePath": source, "policy": { "compression": "zstd" },
    } })));
    let status_after_create = status();
    assert_eq!(
        status_after_create["phase"], "Succeeded",
        "{status_after_create:#}"
    );
    let id = status_after_create["snapshot"]["kopiaSnapshotID"].clone();
    let recorded = format!("{username}@{hostname}:{path}");
    assert_eq!(
        server.snapshots(),
        [(id.as_str().expect("an ID").to_string(), recorded.clone())]
    );

    server.mover_ok(&run(json!({ "verify": { "tier": { "quick": {} } } })));
    let scratch = server.path("scratch");
    server.mover_ok(&run(
        json!({ "verify": { "tier": { "deep": { "scratchPath": scratch } } } }),
    ));
    assert_eq!(
        restored(&scratch, "sub/nested.txt").as_deref(),
        Some("nested\n")
    );

    let by_id = server.path("by-id");
    server.mover_ok(&run(json!({ "restore": {
        "source": { "snapshot": id }, "targetPath": by_id,
    } })));
    assert_eq!(restored(&by_id, "hello.txt").as_deref(), Some("hello\n"));

    let latest = server.path("latest");
    server.mover_ok(&run(json!({ "restore": {
        "source": { "resolve": {
            "username": username, "hostname": hostname, "sourcePath": path, "onMissing": "Fail",
        } },
        "targetPath": latest,
    } })));
    assert_eq!(restored(&latest, "hello.txt").as_deref(), Some("hello\n"));

    let partial = server.path("partial");
    std::fs::create_dir_all(&partial).expect("create target");
    server.mover_ok(&run(json!({ "partialRestore": {
        "source": { "snapshot": id }, "targetPath": partial, "paths": ["sub"],
    } })));
    assert_eq!(
        restored(&partial, "sub/nested.txt").as_deref(),
        Some("nested\n")
    );
    assert_eq!(restored(&partial, "hello.txt"), None);

    // Pinning gives the snapshot a new ID, which has to be reported.
    server.mover_ok(&run(json!({ "snapshotPin": {
        "snapshotId": id, "pin": true, "anchor": { "sourcePath": path },
    } })));
    let pinned = status()["snapshot"]["kopiaSnapshotID"].clone();
    assert_ne!(pinned, id);
    assert_eq!(
        server.snapshots(),
        [(pinned.as_str().expect("an ID").to_string(), recorded)]
    );

    server.mover_ok(&run(json!({ "snapshotDelete": { "snapshotId": pinned } })));
    assert_eq!(server.snapshots(), []);
}

#[test]
fn a_snapshot_lives_under_its_policys_identity() {
    let server = Server::start(&PER_POLICY);
    let repository = server.repository(Trust::Fingerprint, "PerPolicy");
    live(&server, &repository, ("app", "ns", "/data"));
}

/// Without any access rule: everything is under the login. Through a CA bundle, so that
/// every kind of command is proven to find it.
#[test]
fn a_snapshot_lives_under_the_login() {
    let server = Server::start(&[]);
    let repository = server.repository(Trust::CaBundle, "Login");
    live(&server, &repository, ("kopiur", "home", "/ns/app/data"));
}

/// kopia would take the snapshot, fail on its policy, and leave the snapshot behind; one
/// more on every retry of the Job.
#[test]
fn a_rule_for_snapshots_alone_leaves_no_snapshot_behind() {
    let server = Server::start(&[Grant {
        access: "FULL",
        target: "type=snapshot",
    }]);
    let spec = work_spec(
        json!({ "snapshot": { "sourcePath": server.source() } }),
        server.repository(Trust::Fingerprint, "PerPolicy"),
        ("app", "ns", "/data"),
    );
    for _ in 0..2 {
        server.mover_fails(&spec);
    }
    let status = &server.kube.last_patch("/snapshots/n/status")["status"];
    assert_eq!(
        status["failure"]["kopiaErrorClass"], "ServerAccessDenied",
        "{status:#}"
    );
    assert_eq!(server.snapshots(), []);
}

/// The server would do all of this for the login, `--readonly` or not.
#[test]
fn a_read_only_repository_is_left_alone() {
    let server = Server::start(&PER_POLICY);
    let id = server.snapshot_of_someone_else();
    let before = server.snapshots();
    let mut repository = server.repository(Trust::Fingerprint, "PerPolicy");
    repository["kopiaServer"]["mode"] = json!("ReadOnly");
    for operation in [
        json!({ "snapshot": { "sourcePath": server.source() } }),
        json!({ "snapshotPin": { "snapshotId": id, "pin": true } }),
        json!({ "snapshotDelete": { "snapshotId": id } }),
        json!({ "snapshotDeleteBatch": { "items": [{ "snapshotId": id }] } }),
    ] {
        server.mover_fails(&work_spec(
            operation,
            repository.clone(),
            ("app", "ns", "/data"),
        ));
    }
    assert_eq!(server.snapshots(), before);
    let target = server.path("restored");
    server.mover_ok(&work_spec(
        json!({ "restore": { "source": { "snapshot": id }, "targetPath": target } }),
        repository,
        ("app", "ns", "/data"),
    ));
}
