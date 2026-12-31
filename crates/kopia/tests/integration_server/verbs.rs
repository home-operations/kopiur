//! Which kopia verbs work on a server session and which need the repository itself.

use serde_json::Value;

use crate::fixture::{ALICE, KopiaServer};
use crate::golden;

/// Everything a restore or a browse needs works through a server: `ls` by snapshot ID,
/// `show` by object path, `verify`, and a byte-identical `restore`. The order in which `ls`
/// prints entries varies between runs, so a caller that needs an order has to sort.
#[test]
fn read_verbs_work() {
    let server = KopiaServer::start();
    let source = server.source();
    let alice = server.login(ALICE);
    let id = alice.snapshot(&source, "alice@home:/data");
    let listed = alice.ok(&["snapshot", "list", "--json", "--all"]).json();
    let root = listed[0]["rootEntry"]["obj"].as_str().expect("root object");

    let ls = |object: &str| {
        let mut lines: Vec<String> = alice
            .ok(&["ls", "-l", object])
            .stdout
            .lines()
            .map(String::from)
            .collect();
        lines.sort();
        lines
    };
    let by_snapshot = ls(&id);
    assert_eq!(by_snapshot.len(), 2, "{by_snapshot:?}");
    assert_eq!(ls(root), by_snapshot);
    let shown = alice.ok(&["show", &format!("{root}/sub/nested.txt")]);
    assert_eq!(shown.stdout, "nested\n");
    alice.ok(&["snapshot", "verify", "--verify-files-percent=100", &id]);

    let target = server.path("restored");
    alice.ok(&["snapshot", "restore", &id, &target]);
    let read = |root: &str, file: &str| std::fs::read(format!("{root}/{file}")).expect("read");
    for file in ["hello.txt", "sub/nested.txt"] {
        assert_eq!(read(&target, file), read(&source, file));
    }
}

/// Tags survive the trip through the server and still filter listings, so ownership
/// markers on snapshots keep working.
#[test]
fn snapshot_tags_round_trip() {
    let server = KopiaServer::start();
    let source = server.source();
    let alice = server.login(ALICE);
    alice.snapshot(&source, "alice@home:/untagged");
    alice.ok(&[
        "snapshot",
        "create",
        "--no-progress",
        "--tags=owner:kopiur",
        "--override-source=alice@home:/tagged",
        &source,
    ]);
    assert_eq!(
        alice.identities(&["--all", "--tags=owner:kopiur"]),
        ["alice@home:/tagged"]
    );
}

/// Pinning rewrites the manifest, so the snapshot gets a new ID and the old one is gone.
/// A recorded ID has to be looked up again after every pin or unpin.
#[test]
fn pin_changes_the_snapshot_id() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);
    let before = alice.snapshot(&server.source(), "alice@home:/data");
    alice.ok(&["snapshot", "pin", &before, "--add=keep"]);

    let after = alice.list(&["--all"]);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_ne!(after[0].0, before);
}

/// Maintenance, throttling, format parameters and blob access all fail with one and the
/// same sentence. They are not permission problems and no ACL grants them: these verbs
/// belong to whoever holds the repository password.
#[test]
fn owner_verbs_need_a_direct_connection() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);
    let direct_only: [&[&str]; 9] = [
        &["maintenance", "run"],
        &["maintenance", "info", "--json"],
        &["maintenance", "set", "--owner=me"],
        &["repository", "set-parameters", "--epoch-min-duration=1h"],
        &["repository", "throttle", "get"],
        &[
            "repository",
            "throttle",
            "set",
            "--upload-bytes-per-second=1000",
        ],
        &["repository", "validate-provider"],
        &["blob", "list"],
        &["content", "stats"],
    ];
    for args in direct_only {
        let out = alice.fails(args);
        golden::assert_stderr(&server, "direct_only.txt", &out.stderr, &[]);
    }
}

/// `repository sync-to` refuses with a sentence of its own, so recognising the refusal
/// takes two patterns, not one.
#[test]
fn sync_to_has_its_own_refusal() {
    let server = KopiaServer::start();
    let target = server.path("sync-target");
    std::fs::create_dir(&target).expect("create sync target");
    let out =
        server
            .login(ALICE)
            .fails(&["repository", "sync-to", "filesystem", "--path", &target]);
    golden::assert_stderr(&server, "sync_to_direct_only.txt", &out.stderr, &[]);
}

/// `policy show --json` and `snapshot list --json` have the same shape as on a direct
/// connection, so the existing models parse both.
#[test]
fn json_output_matches_a_direct_connection() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);
    alice.snapshot(&server.source(), "alice@home:/data");
    alice.ok(&["policy", "set", "alice@home:/data", "--keep-latest=4"]);

    let queries: [&[&str]; 2] = [
        &["snapshot", "list", "--all", "--json"],
        &["policy", "show", "alice@home:/data", "--json"],
    ];
    // A fresh direct connection: the admin's own cache may predate the server's writes.
    let direct = server.client("direct", "repo-pw");
    direct.ok(&[
        "repository",
        "connect",
        "filesystem",
        "--path",
        &server.path("repo"),
    ]);
    for args in queries {
        let through_server: Value = alice.ok(args).json();
        assert_eq!(through_server, direct.ok(args).json(), "{args:?}");
    }
}
