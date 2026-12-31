//! What does, and does not, stop a client from writing through a server.
//!
//! On a direct connection `--readonly` rejects writes in the storage layer. A server
//! client has no storage layer: it sends manifests and contents to the server, which
//! only consults its ACLs. Kopiur marks source connections read-only to protect them,
//! and that protection does not exist here.

use serde_json::json;

use crate::fixture::{ALICE, BOB, Client, KopiaServer, snapshot_args};

/// Whether each writing verb went through, in the order it is attempted.
#[derive(Debug, PartialEq)]
struct Writes {
    create: bool,
    pin: bool,
    policy_set: bool,
    policy_delete: bool,
    snapshot_delete: bool,
}

const ALL_ALLOWED: Writes = Writes {
    create: true,
    pin: true,
    policy_set: true,
    policy_delete: true,
    snapshot_delete: true,
};
const ALL_DENIED: Writes = Writes {
    create: false,
    pin: false,
    policy_set: false,
    policy_delete: false,
    snapshot_delete: false,
};

/// Try every writing verb on `user@host:/seed`, which already has one snapshot and a
/// policy, judging each by what the repository holds afterwards and not by exit code.
fn attempt_writes(server: &KopiaServer, client: &Client, login: &str) -> Writes {
    let seed = format!("{login}:/seed");
    let source = server.source();
    let ids = || client.list(&[&seed]);
    let has_policy = || {
        let show = client.ok(&["policy", "show", &seed, "--json"]).json();
        show["retention"]["keepLatest"].clone()
    };

    let before = ids();
    assert_eq!(before.len(), 1, "seeded");
    client.run(&snapshot_args(&source, &seed));
    let create = ids().len() == 2;

    let id = before[0].0.clone();
    client.run(&["snapshot", "pin", &id, "--add=keep"]);
    let pin = !ids().iter().any(|(i, _)| *i == id);

    assert_eq!(has_policy(), json!(6), "seeded");
    client.run(&["policy", "set", &seed, "--keep-latest=7"]);
    let policy_set = has_policy() == json!(7);
    client.run(&["policy", "delete", &seed]);
    let policy_delete = has_policy() == json!(10);

    let rows = ids();
    client.run(&["snapshot", "delete", &rows[0].0, "--delete"]);
    let snapshot_delete = ids().len() == rows.len() - 1;
    Writes {
        create,
        pin,
        policy_set,
        policy_delete,
        snapshot_delete,
    }
}

/// One snapshot and one policy under each login's own identity, written directly.
fn seed(content: &str, admin: &Client) {
    for login in [ALICE, BOB] {
        let identity = format!("{login}:/seed");
        admin.snapshot(content, &identity);
        admin.ok(&["policy", "set", &identity, "--keep-latest=6"]);
    }
}

/// A seeded server with kopia's default rules plus whatever `configure` adds.
fn seeded(configure: impl FnOnce(&Client)) -> KopiaServer {
    let content = tempfile::tempdir().expect("tempdir");
    std::fs::write(content.path().join("seed.txt"), "seed\n").expect("write");
    let path = crate::fixture::path_str(content.path());
    KopiaServer::start_with(|admin| {
        seed(&path, admin);
        admin.ok(&["server", "acl", "enable"]);
        configure(admin);
    })
}

fn grant_read(admin: &Client, login: &str) {
    for target in ["type=snapshot", "type=policy"] {
        admin.ok(&[
            "server",
            "acl",
            "add",
            "--user",
            login,
            "--access=READ",
            "--target",
            target,
        ]);
    }
}

/// `repository connect server --readonly` stores `"readonly": true` in the client config
/// and `repository status` repeats it, yet snapshot create, pin and delete and policy set
/// and delete all go through. Neither the flag nor the reported status may be taken as
/// protection for a repository reached through a server.
#[test]
fn readonly_connection_still_writes() {
    let server = seeded(|_| {});
    let alice = server.login_with(ALICE, &["--readonly"]);
    assert_eq!(alice.config()["readonly"], json!(true));

    assert_eq!(attempt_writes(&server, &alice, ALICE), ALL_ALLOWED);

    let status = alice.ok(&["repository", "status", "--json"]).json();
    assert_eq!(status["clientOptions"]["readonly"], json!(true));
}

/// `repository set-client --read-only` sets the same config key on an existing
/// connection, and is just as ineffective. There is no client-side switch to fall back on.
#[test]
fn set_client_read_only_still_writes() {
    let server = seeded(|_| {});
    let alice = server.login(ALICE);
    assert_eq!(alice.config().get("readonly"), None);
    alice.ok(&["repository", "set-client", "--read-only"]);
    assert_eq!(alice.config()["readonly"], json!(true));

    assert_eq!(attempt_writes(&server, &alice, ALICE), ALL_ALLOWED);
}

/// Rules only add up: a `READ` rule for a login does not narrow kopia's default rule that
/// gives everyone `FULL` on their own `user@host`. Granting `READ` does not make a login
/// read-only.
#[test]
fn read_rule_does_not_narrow_the_default_own_identity_rule() {
    let server = seeded(|admin| grant_read(admin, BOB));
    let bob = server.login(BOB);
    assert_eq!(attempt_writes(&server, &bob, BOB), ALL_ALLOWED);
}

/// With the default `FULL` rules for the login's own snapshots and policies deleted, a
/// `READ` rule does enforce read-only access: every write is refused and reading still
/// works. Only the server's administrator can arrange this, and removing those rules
/// affects every login on the server.
#[test]
fn read_rule_enforces_once_the_default_full_rules_are_gone() {
    let server = seeded(|admin| {
        grant_read(admin, BOB);
        let rules = admin.ok(&["server", "acl", "list", "--json"]).json();
        for rule in rules.as_array().expect("array") {
            let own_data = rule["user"] == json!("*@*")
                && rule["access"] == json!("FULL")
                && rule["target"]["type"] != json!("user");
            if own_data {
                let id = rule["id"].as_str().expect("id");
                admin.ok(&["server", "acl", "delete", id, "--delete"]);
            }
        }
    });
    let bob = server.login(BOB);
    assert_eq!(attempt_writes(&server, &bob, BOB), ALL_DENIED);

    let rows = bob.list(&["bob@home:/seed"]);
    let target = server.path("restored");
    bob.ok(&["snapshot", "restore", &rows[0].0, &target]);
    let restored = std::fs::read_to_string(format!("{target}/seed.txt")).expect("restored file");
    assert_eq!(restored, "seed\n");
}
