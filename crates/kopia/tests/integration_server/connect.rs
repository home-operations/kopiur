//! Connecting: what kopia records, what it reports back, and how each refusal reads.

use serde_json::json;

use crate::fixture::{ALICE, KopiaServer, as_refs, connect_args, snapshot_args};
use crate::golden;

/// `repository status --json` succeeds against a server but carries nothing that
/// identifies the repository: `uniqueIDHex` is an empty string, and storage and formats
/// are zero values. Kopiur has to pin a server repository by its URL, and must not read
/// `""` as an ID that merely has not been seen yet.
#[test]
fn status_json_has_an_empty_unique_id() {
    let server = KopiaServer::start();
    let out = server.login(ALICE).ok(&["repository", "status", "--json"]);

    let status = out.json();
    assert_eq!(status["uniqueIDHex"], json!(""));
    assert_eq!(status["storage"], json!({ "type": "", "config": null }));
    assert_eq!(status["clientOptions"]["username"], json!("alice"));
    assert_eq!(status["clientOptions"]["hostname"], json!("home"));
    golden::assert_json(&server, "status.json", &out.stdout, &[]);
}

/// The cache flags used for direct connections work unchanged and land in the config, so
/// one set of cache settings serves both kinds of repository.
#[test]
fn cache_flags_are_honoured() {
    let server = KopiaServer::start();
    let alice = server.login_with(
        ALICE,
        &[
            "--content-cache-size-mb=50",
            "--content-cache-size-limit-mb=60",
            "--metadata-cache-size-mb=20",
            "--metadata-cache-size-limit-mb=30",
            "--max-list-cache-duration=1m",
        ],
    );
    const MIB: u64 = 1 << 20;
    let caching = &alice.config()["caching"];
    assert_eq!(caching["maxCacheSize"], json!(50 * MIB));
    assert_eq!(caching["contentCacheSizeLimitBytes"], json!(60 * MIB));
    assert_eq!(caching["maxMetadataCacheSize"], json!(20 * MIB));
    assert_eq!(caching["metadataCacheSizeLimitBytes"], json!(30 * MIB));
    assert_eq!(caching["maxListCacheDuration"], json!(60));
}

/// A wrong password and an account that does not exist produce the same message, so
/// Kopiur's diagnosis has to name both causes. A failed connect leaves no config behind.
#[test]
fn wrong_password_and_unregistered_user_read_the_same() {
    let server = KopiaServer::start();

    let wrong = server.client("wrong-password", "not-the-password");
    let out = wrong.fails(&as_refs(&server.connect_args(ALICE, &[])));
    golden::assert_stderr(&server, "connect_wrong_password.txt", &out.stderr, &[]);
    assert!(!wrong.config_path().exists());

    let nobody = server.client("unregistered", "any-password");
    let unknown = nobody.fails(&as_refs(&server.connect_args("nobody@home", &[])));
    golden::assert_stderr(
        &server,
        "connect_unregistered_user.txt",
        &unknown.stderr,
        &[],
    );
    assert_eq!(
        unknown.stderr.replace("nobody@home", ALICE),
        out.stderr,
        "kopia now distinguishes the two; the diagnosis could too"
    );
}

/// A client whose password stops being valid after it connected fails on its next command
/// with the same denial, under a different final prefix. The stored config is not enough
/// to keep working, so a rotated password has to be noticed on ordinary verbs too.
#[test]
fn password_is_checked_on_every_command() {
    let server = KopiaServer::start();
    let stale = server.login(ALICE).with_password("not-the-password");
    let out = stale.fails(&["snapshot", "list", "--all", "--json"]);
    golden::assert_stderr(&server, "open_wrong_password.txt", &out.stderr, &[]);
}

/// A stopped server fails connects and later commands at once with `connection refused`,
/// which is distinct from every authentication and certificate failure. That lets an
/// outage be reported as an outage, never as a missing or unusable repository.
#[test]
fn stopped_server_reads_as_connection_refused() {
    let mut server = KopiaServer::start();
    let source = server.source();
    let alice = server.login(ALICE);
    server.stop();
    // Another test's server may be handed the freed port at any moment. Nothing can take
    // the privileged port 1, and a client cannot tell the two refusals apart.
    server.url = "https://127.0.0.1:1".into();
    alice.repoint(&server.url);

    let list = alice.fails(&["snapshot", "list", "--all", "--json"]);
    golden::assert_stderr(&server, "open_server_stopped.txt", &list.stderr, &[]);
    // Even `status`, which prints only local data, needs the server.
    let status = alice.fails(&["repository", "status", "--json"]);
    assert_eq!(status.stderr, list.stderr);
    assert_eq!(status.stdout, "");
    let create = alice.fails(&snapshot_args(&source, "alice@home:/data"));
    assert_eq!(create.stderr, list.stderr);

    let connect = server
        .client("late", "alice-pw")
        .fails(&as_refs(&server.connect_args(ALICE, &[])));
    golden::assert_stderr(&server, "connect_server_stopped.txt", &connect.stderr, &[]);
}

/// Only `https://` URLs are accepted, and a trailing slash is dropped before the URL is
/// stored. A parsed URL type should therefore treat both spellings as one server.
#[test]
fn url_must_be_https_and_loses_its_trailing_slash() {
    let server = KopiaServer::start();

    let plain = server.url.replace("https://", "http://");
    let out = server
        .client("plain-http", "alice-pw")
        .fails(&as_refs(&connect_args(&plain, None, ALICE, &[])));
    golden::assert_stderr(&server, "connect_http_url.txt", &out.stderr, &[]);

    let slash = format!("{}/", server.url);
    let client = server.client("slash", "alice-pw");
    client.ok(&as_refs(&connect_args(
        &slash,
        Some(&server.fingerprint),
        ALICE,
        &[],
    )));
    assert_eq!(client.config()["apiServer"]["url"], json!(server.url));
}
