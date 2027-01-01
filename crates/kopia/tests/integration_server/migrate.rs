//! `snapshot migrate` with a server on both sides.

use crate::fixture::{ALICE, BOB, KopiaServer, as_refs, path_str};

const DESTINATION_PASSWORD: &str = "destination-pw";

/// Migrating from one server to another works, including repeat runs, which skip what is
/// already there. But when the destination refuses some snapshots, kopia logs a line per
/// source, copies the rest and exits 0. Replicating to a server would need to compare
/// both listings afterwards: the exit code reports a partial copy as success.
///
/// The two servers know the login under different passwords. The source is opened with the
/// one its config persisted, the destination with `KOPIA_PASSWORD`.
#[test]
fn works_between_servers_but_hides_refused_sources() {
    let from = KopiaServer::start_with(|admin| {
        admin.ok(&["server", "acl", "enable"]);
        admin.ok(&[
            "server",
            "acl",
            "add",
            "--user",
            BOB,
            "--access=READ",
            "--target=type=snapshot",
        ]);
    });
    let source = from.source();
    from.login(ALICE).snapshot(&source, "alice@home:/data");
    let from_bob = from.login(BOB);
    from_bob.snapshot(&source, "bob@home:/data");

    let to = KopiaServer::start_with(|admin| {
        admin.ok(&["server", "acl", "enable"]);
        let password = format!("--user-password={DESTINATION_PASSWORD}");
        admin.ok(&["server", "user", "set", BOB, &password]);
    });
    let to_bob = to.client("bob", DESTINATION_PASSWORD);
    to_bob.ok(&as_refs(&to.connect_args(BOB, &[])));
    let config = path_str(&from_bob.config_path());
    let args = [
        "snapshot",
        "migrate",
        "--source-config",
        &config,
        "--all",
        "--no-policies",
        "--no-progress",
    ];

    let first = to_bob.run_without_shared_cache(&args);
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(
        first.stderr.contains(
            "unable to migrate source: cannot save manifest: error putting manifest: access denied"
        ),
        "{first:?}"
    );
    assert_eq!(to_bob.identities(&["--all"]), ["bob@home:/data"]);

    let second = to_bob.run_without_shared_cache(&args);
    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        second.stderr.contains("already migrated bob@home:/data"),
        "{second:?}"
    );
    assert_eq!(to_bob.identities(&["--all"]), ["bob@home:/data"]);

    // Snapshots keep their start time, which is what a comparison would match on.
    let start = |client: &crate::fixture::Client| {
        let listed = client.ok(&["snapshot", "list", "--json", "bob@home:/data"]);
        listed.json()[0]["startTime"].clone()
    };
    assert_eq!(start(&from_bob), start(&to_bob));
}
