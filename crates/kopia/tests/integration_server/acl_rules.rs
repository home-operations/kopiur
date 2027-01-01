//! Managing the rules themselves with `server acl`.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::fixture::{ALICE, BOB, Client, KopiaServer, snapshot_args};
use crate::golden;

fn rules(admin: &Client) -> Vec<Value> {
    let listed = admin.ok(&["server", "acl", "list", "--json"]).json();
    listed.as_array().expect("acl list is an array").clone()
}

fn add<'a>(user: &'a str, access: &'a str, target: &'a str) -> [&'a str; 9] {
    [
        "server", "acl", "add", "--user", user, "--access", access, "--target", target,
    ]
}

/// The shape of `acl list --json`, before `acl enable` (an empty array) and after it (six
/// rules for `*@*`). `target` holds the type and its filters in one flat object, and
/// `OWN_USER`/`OWN_HOST` are literal placeholders. Hosting a server means reconciling a
/// desired rule set against exactly this.
#[test]
fn enable_installs_the_default_rules() {
    let server = KopiaServer::start_with(|admin| {
        assert_eq!(rules(admin), Vec::<Value>::new());
        admin.ok(&["server", "acl", "enable"]);
    });
    let out = server.admin.ok(&["server", "acl", "list", "--json"]);

    let listed = rules(&server.admin);
    let kinds: BTreeSet<_> = listed
        .iter()
        .map(|r| {
            assert_eq!(r["user"], json!("*@*"));
            let part = |v: &Value| v.as_str().expect("string").to_string();
            (part(&r["target"]["type"]), part(&r["access"]))
        })
        .collect();
    let expected = [
        ("content", "APPEND"),
        ("policy", "FULL"),
        ("policy", "READ"),
        ("snapshot", "FULL"),
        ("user", "FULL"),
    ]
    .map(|(t, a)| (t.to_string(), a.to_string()));
    assert_eq!(kinds, BTreeSet::from(expected));

    // IDs are random; number them in listing order.
    let ids: Vec<(String, String)> = listed
        .iter()
        .enumerate()
        .map(|(i, r)| (r["id"].as_str().expect("id").into(), format!("{i:032x}")))
        .collect();
    let ids: Vec<_> = ids.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    golden::assert_json(&server, "acl_list.json", &out.stdout, &ids);
}

/// Adding a rule first turns ACLs on WITHOUT the defaults, and `acl enable` then refuses.
/// Every other login still connects but can no longer see or write its own snapshots. The
/// defaults must be installed before any rule is added; `enable --reset` recovers, at the
/// price of dropping the rules added so far.
#[test]
fn a_rule_added_before_enable_drops_the_defaults() {
    let server = KopiaServer::start_with(|admin| {
        admin.ok(&add(BOB, "FULL", "type=snapshot"));
        let listed = rules(admin);
        assert_eq!(listed.len(), 1, "{listed:?}");
    });

    let alice = server.login(ALICE);
    assert_eq!(alice.identities(&["--all"]), Vec::<String>::new());
    let out = alice.fails(&snapshot_args(&server.source(), "alice@home:/data"));
    // Preceded by a multi-kilobyte Go stack trace, hence not a fixture.
    assert!(out.stderr.contains("access denied"), "{out:?}");

    let enable = server.admin.fails(&["server", "acl", "enable"]);
    golden::assert_stderr(&server, "acl_already_enabled.txt", &enable.stderr, &[]);

    server.admin.ok(&["server", "acl", "enable", "--reset"]);
    let listed = rules(&server.admin);
    assert_eq!(listed.len(), 6, "{listed:?}");
    assert!(listed.iter().all(|r| r["user"] == json!("*@*")));
}

/// Re-adding an identical rule succeeds without a duplicate, but rewrites it under a new
/// ID. The same user and target with a different access fails unless `--overwrite` is
/// given. A rule is identified by its user and target, never by its ID.
#[test]
fn adding_is_idempotent_and_changing_needs_overwrite() {
    let server = KopiaServer::start();
    let admin = &server.admin;
    let for_bob = || -> Vec<Value> {
        let mut listed = rules(admin);
        listed.retain(|r| r["user"] == json!(BOB));
        listed
    };

    admin.ok(&add(BOB, "FULL", "type=snapshot"));
    let first = for_bob();
    admin.ok(&add(BOB, "FULL", "type=snapshot"));
    let readded = for_bob();
    assert_eq!(readded.len(), 1, "{readded:?}");
    assert_eq!(readded[0]["access"], json!("FULL"));
    assert_ne!(readded[0]["id"], first[0]["id"]);

    let changed = add(BOB, "READ", "type=snapshot");
    let conflict = admin.fails(&changed);
    golden::assert_stderr(&server, "acl_add_conflict.txt", &conflict.stderr, &[]);
    assert_eq!(for_bob(), readded);

    admin.ok(&[&changed[..], &["--overwrite"]].concat());
    let replaced = for_bob();
    assert_eq!(replaced.len(), 1, "{replaced:?}");
    assert_eq!(replaced[0]["access"], json!("READ"));
}

/// Users need the `user@host` form and target types come from a fixed set; kopia names the
/// valid values. Filters are extra labels on the target and are not checked against real
/// identities.
#[test]
fn rules_are_validated_when_added() {
    let server = KopiaServer::start();
    let admin = &server.admin;

    let user = admin.fails(&add("bob", "READ", "type=snapshot"));
    golden::assert_stderr(&server, "acl_add_invalid_user.txt", &user.stderr, &[]);
    let target = admin.fails(&add(BOB, "READ", "type=repository"));
    golden::assert_stderr(&server, "acl_add_invalid_target.txt", &target.stderr, &[]);

    let filtered = "type=snapshot,username=app,hostname=ns,path=/data";
    admin.ok(&add(BOB, "READ", filtered));
    let targets: Vec<Value> = rules(admin).iter().map(|r| r["target"].clone()).collect();
    assert!(
        targets.contains(&json!({
            "type": "snapshot", "username": "app", "hostname": "ns", "path": "/data"
        })),
        "{targets:?}"
    );
}

/// `acl delete <id>` only previews and still exits 0; the rule goes away with `--delete`.
/// An unknown ID also exits 0, so success alone does not prove that a rule was removed.
#[test]
fn delete_is_a_dry_run_without_the_flag() {
    let server = KopiaServer::start();
    let admin = &server.admin;
    let id = rules(admin)[0]["id"].as_str().expect("id").to_string();

    admin.ok(&["server", "acl", "delete", &id]);
    admin.ok(&["server", "acl", "delete", golden::SNAPSHOT_ID, "--delete"]);
    assert_eq!(rules(admin).len(), 6);
    admin.ok(&["server", "acl", "delete", &id, "--delete"]);
    assert_eq!(rules(admin).len(), 5);
}
