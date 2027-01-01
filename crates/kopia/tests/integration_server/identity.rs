//! What a login may do under its OWN `user@host` with only kopia's default rules.
//!
//! This is the ground the `Login` snapshot identity stands on: many policies share one
//! login by giving each its own path, and nobody has to add an ACL rule for it.

use serde_json::json;

use crate::fixture::{ALICE, Client, KopiaServer};

/// Two paths that only differ in where a `/` was escaped, as `%2F`-encoded components.
const FIRST: &str = "alice@home:/ns%2Fa/app/data";
const SECOND: &str = "alice@home:/ns/a%2Fapp/data";

fn whole_lifecycle_under_other_paths(server: &KopiaServer) {
    let source = server.source();
    let alice = server.login(ALICE);

    let first = alice.snapshot(&source, FIRST);
    let second = alice.snapshot(&source, SECOND);
    assert_eq!(alice.list(&[FIRST]), [(first.clone(), FIRST.into())]);
    assert_eq!(alice.list(&[SECOND]), [(second.clone(), SECOND.into())]);

    alice.ok(&["policy", "set", ALICE, "--keep-latest=7"]);
    alice.ok(&["policy", "set", FIRST, "--keep-latest=5"]);
    assert_eq!(keep_latest(&alice, FIRST), json!(5));
    assert_eq!(keep_latest(&alice, SECOND), json!(7));
    alice.ok(&["policy", "delete", FIRST]);
    assert_eq!(keep_latest(&alice, FIRST), json!(7));

    let newest = alice.expire_down_to_one(&source, FIRST);
    assert_ne!(newest, first);
    alice.ok(&["snapshot", "delete", &second, "--delete"]);
    assert_eq!(alice.list(&["--all"]), [(newest, FIRST.into())]);
}

fn keep_latest(client: &Client, target: &str) -> serde_json::Value {
    client.ok(&["policy", "show", target, "--json"]).json()["retention"]["keepLatest"].clone()
}

/// A login can create, list, expire and delete snapshots, and set and delete policies, at
/// its own `user@host` scope and under any path there, including paths that do not exist
/// on the client. Percent-escapes are stored and matched verbatim, so an injective
/// encoding of the policy identity into the path keeps histories apart.
#[test]
fn login_owns_every_path_under_its_identity() {
    whole_lifecycle_under_other_paths(&KopiaServer::start());
}

/// The same holds on a server where nobody ever ran `acl enable`: ACLs are not a
/// precondition for logging in or for using the login's own identity.
#[test]
fn login_owns_every_path_without_acls_enabled() {
    whole_lifecycle_under_other_paths(&KopiaServer::start_with(|_| {}));
}

/// `snapshot list user@host` is not a prefix search: without a path it matches nothing,
/// even for the login's own snapshots, and still exits 0. Asking for a pathless identity
/// therefore reads as "no snapshots", so an identity needs its path before it reaches
/// kopia.
#[test]
fn pathless_identity_lists_nothing() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);
    alice.snapshot(&server.source(), FIRST);

    assert_eq!(alice.identities(&[ALICE]), Vec::<String>::new());
    // Nor is a parent path a prefix of its children.
    assert_eq!(
        alice.identities(&["alice@home:/ns%2Fa"]),
        Vec::<String>::new()
    );
    assert_eq!(alice.identities(&["--all"]), [FIRST]);
}
