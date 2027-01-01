//! What a login can see and touch outside its own identity, and what grants change that.

use serde_json::json;

use crate::fixture::{ALICE, BOB, Client, KopiaServer, as_refs, snapshot_args};
use crate::golden;

const APP: &str = "app@ns:/data";

fn grant(admin: &Client, access: &str, target: &str) {
    let access = format!("--access={access}");
    let target = format!("--target={target}");
    admin.ok(&["server", "acl", "add", "--user", BOB, &access, &target]);
}

fn start_with_grants(grants: &[(&str, &str)]) -> KopiaServer {
    KopiaServer::start_with(|admin| {
        admin.ok(&["server", "acl", "enable"]);
        for (access, target) in grants {
            grant(admin, access, target);
        }
    })
}

/// Without a grant, snapshots and policies of another identity cannot be written, and
/// neither can the global policy. Kopiur needs extra rules to record each policy's own
/// identity.
#[test]
fn other_identities_are_denied_by_default() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);
    let source = server.source();

    let create = alice.fails(&snapshot_args(&source, APP));
    golden::assert_stderr(&server, "snapshot_create_denied.txt", &create.stderr, &[]);
    let policy = alice.fails(&["policy", "set", APP, "--keep-latest=5"]);
    golden::assert_stderr(&server, "policy_set_denied.txt", &policy.stderr, &[]);
    let global = alice.fails(&["policy", "set", "--global", "--keep-latest=5"]);
    golden::assert_stderr(&server, "policy_set_global_denied.txt", &global.stderr, &[]);
    assert_eq!(server.admin.identities(&["--all"]), Vec::<String>::new());
}

/// Another user's snapshots are left out of listings without any error or hint, whether
/// listed with `--all` or by exact identity. "Not listed" cannot be read as "gone".
#[test]
fn hidden_snapshots_are_silently_absent_from_listings() {
    let server = KopiaServer::start();
    let source = server.source();
    server.login(BOB).snapshot(&source, "bob@home:/data");

    let alice = server.login(ALICE);
    for args in [["--all"], ["bob@home:/data"]] {
        let mut argv = vec!["snapshot", "list", "--json"];
        argv.extend(args);
        let out = alice.ok(&argv);
        assert_eq!(out.json(), json!([]));
        assert_eq!(out.stderr, "");
    }
}

/// Acting on a hidden snapshot by ID says `access denied`, while an ID that does not
/// exist says `no snapshots matched`. So `snapshot delete` CAN tell "not yours" from
/// "already gone", unlike a listing. Restore cannot: it reports a hidden snapshot as
/// `object not found`.
#[test]
fn hidden_and_missing_snapshots_fail_differently_on_delete() {
    let server = KopiaServer::start();
    let source = server.source();
    let hidden = server.login(BOB).snapshot(&source, "bob@home:/data");
    let alice = server.login(ALICE);
    let ids = [(hidden.as_str(), golden::SNAPSHOT_ID)];

    let denied = alice.fails(&["snapshot", "delete", &hidden, "--delete"]);
    golden::assert_stderr(&server, "snapshot_delete_hidden.txt", &denied.stderr, &ids);
    let missing = alice.fails(&["snapshot", "delete", golden::SNAPSHOT_ID, "--delete"]);
    golden::assert_stderr(&server, "snapshot_delete_missing.txt", &missing.stderr, &[]);
    let restore = alice.fails(&["snapshot", "restore", &hidden, &server.path("restored")]);
    golden::assert_stderr(
        &server,
        "snapshot_restore_hidden.txt",
        &restore.stderr,
        &ids,
    );

    assert_eq!(
        server.login(BOB).identities(&["--all"]),
        ["bob@home:/data"],
        "the hidden snapshot survives"
    );
}

/// Deleting a snapshot the login owns a SECOND time gives the same `no snapshots matched`
/// text as an ID that never existed, on the client that deleted it and on a fresh one. A
/// retried deletion can therefore be recognised as already done.
#[test]
fn repeated_delete_reads_as_missing() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);
    let id = alice.snapshot(&server.source(), "alice@home:/data");
    alice.ok(&["snapshot", "delete", &id, "--delete"]);

    let fresh = server.client("fresh", "alice-pw");
    fresh.ok(&as_refs(&server.connect_args(ALICE, &[])));
    for client in [&alice, &fresh] {
        let again = client.fails(&["snapshot", "delete", &id, "--delete"]);
        let ids = [(id.as_str(), golden::SNAPSHOT_ID)];
        golden::assert_stderr(&server, "snapshot_delete_missing.txt", &again.stderr, &ids);
    }
}

/// `snapshot delete a b` is all or nothing. When one ID fails, the others are still there
/// afterwards, even though kopia already printed `Deleting snapshot` for them. A batch
/// has to be retried without the refused ID, and that line is not proof of deletion.
#[test]
fn one_refused_id_undoes_a_batch_delete() {
    let server = KopiaServer::start();
    let source = server.source();
    let hidden = server.login(BOB).snapshot(&source, "bob@home:/data");
    let alice = server.login(ALICE);
    let own = alice.snapshot(&source, "alice@home:/data");

    for refused in [hidden.as_str(), golden::SNAPSHOT_ID] {
        let out = alice.fails(&["snapshot", "delete", &own, refused, "--delete"]);
        assert!(
            out.stderr.contains(&format!("Deleting snapshot {own}")),
            "{out:?}"
        );
        assert_eq!(alice.identities(&["--all"]), ["alice@home:/data"]);
    }
}

/// `policy show` for an identity the login may not read exits 0 with the inherited
/// defaults, as if no policy existed. A policy read back through a server is only
/// trustworthy for identities the login has access to.
#[test]
fn hidden_policy_shows_as_the_default() {
    let server = KopiaServer::start_with(|admin| {
        admin.ok(&["server", "acl", "enable"]);
        admin.ok(&["policy", "set", APP, "--keep-latest=3"]);
    });
    let show = |client: &Client| {
        client.ok(&["policy", "show", APP, "--json"]).json()["retention"]["keepLatest"].clone()
    };
    assert_eq!(show(&server.admin), json!(3));
    assert_eq!(show(&server.login(ALICE)), json!(10));
}

/// Snapshot rules do not protect content: anyone who can log in and knows an object ID can
/// read the data behind it. Separation between logins is about manifests, not bytes.
#[test]
fn content_is_readable_by_object_id_across_logins() {
    let server = KopiaServer::start();
    let source = server.source();
    let created = server
        .login(BOB)
        .ok(&snapshot_args(&source, "bob@home:/data"))
        .json();
    let root = created["rootEntry"]["obj"].as_str().expect("root object");

    let shown = server
        .login(ALICE)
        .ok(&["show", &format!("{root}/hello.txt")]);
    assert_eq!(shown.stdout, "hello from kopia\n");
}

/// `FULL` on `type=snapshot` plus `FULL` on `type=policy` is sufficient to work under any
/// identity. It is also broad: the login then sees and deletes every user's snapshots,
/// and can rewrite the global policy.
#[test]
fn snapshot_and_policy_rules_allow_any_identity() {
    let server = start_with_grants(&[("FULL", "type=snapshot"), ("FULL", "type=policy")]);
    let source = server.source();
    let foreign = server.login(ALICE).snapshot(&source, "alice@home:/data");

    let bob = server.login(BOB);
    bob.ok(&["policy", "set", APP, "--keep-latest=5"]);
    let app = bob.expire_down_to_one(&source, APP);
    bob.ok(&["policy", "delete", APP]);
    assert_eq!(bob.identities(&["--all"]), ["alice@home:/data", APP]);

    bob.ok(&["snapshot", "delete", &foreign, &app, "--delete"]);
    assert_eq!(bob.identities(&["--all"]), Vec::<String>::new());
    bob.ok(&["policy", "set", "--global", "--keep-latest=9"]);
}

/// With the snapshot rule but not the policy rule, `snapshot create` exits 1 and the
/// snapshot EXISTS: kopia saves the manifest, then fails to mark the source's policy as
/// manual. Every retry adds another. A half-granted login must be detected before the
/// first create, for which a `policy set` on the same identity is enough.
#[test]
fn snapshot_rule_alone_fails_the_create_but_keeps_the_snapshot() {
    let server = start_with_grants(&[("FULL", "type=snapshot")]);
    let source = server.source();
    let bob = server.login(BOB);

    bob.fails(&["policy", "set", APP, "--keep-latest=5"]);
    assert_eq!(bob.identities(&["--all"]), Vec::<String>::new());

    let out = bob.fails(&snapshot_args(&source, APP));
    golden::assert_stderr(
        &server,
        "snapshot_create_policy_denied.txt",
        &out.stderr,
        &[],
    );
    assert_eq!(out.stdout, "", "no JSON, so no ID to clean up with");
    assert_eq!(bob.identities(&["--all"]), [APP]);

    bob.fails(&snapshot_args(&source, APP));
    assert_eq!(bob.identities(&["--all"]), [APP, APP]);
}

/// `READ` makes other snapshots visible but neither writable nor deletable; `APPEND` adds
/// creating without deleting. Delete under both reads differently from a hidden ID.
#[test]
fn read_and_append_rules_do_not_allow_delete() {
    for (access, may_create) in [("READ", false), ("APPEND", true)] {
        let server = start_with_grants(&[(access, "type=snapshot"), ("FULL", "type=policy")]);
        let source = server.source();
        let foreign = server.login(ALICE).snapshot(&source, "alice@home:/data");
        let bob = server.login(BOB);
        assert_eq!(bob.identities(&["--all"]), ["alice@home:/data"]);

        let create = bob.run(&snapshot_args(&source, APP));
        assert_eq!(create.code == Some(0), may_create, "{access}: {create:?}");

        let delete = bob.fails(&["snapshot", "delete", &foreign, "--delete"]);
        // The line also carries the snapshot's start time, so no whole-text fixture.
        assert!(
            delete.stderr.trim_end().ends_with(&format!(
                "error deleting {foreign}: error deleting manifest: access denied"
            )),
            "{access}: {delete:?}"
        );
    }
}
