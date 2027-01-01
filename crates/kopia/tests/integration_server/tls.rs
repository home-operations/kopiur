//! How a client decides to trust the server's certificate.

use serde_json::json;

use crate::fixture::{ALICE, Client, KopiaServer, Tls, as_refs, connect_args, path_str};
use crate::golden;

/// Stand-in for a fingerprint the client pinned but the server does not present.
const PINNED_FINGERPRINT: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

fn connect_by_ca(server: &KopiaServer, client: &Client) -> crate::fixture::Out {
    client.run(&as_refs(&connect_args(&server.url, None, ALICE, &[])))
}

fn trusting(server: &KopiaServer, name: &str) -> Client {
    server
        .client(name, "alice-pw")
        .with_env("SSL_CERT_FILE", &path_str(&server.cert_path()))
}

/// The fingerprint is compared as bare hex: upper case is accepted, the colon-separated
/// form `openssl` prints is not. User input has to have its colons stripped.
#[test]
fn fingerprint_accepts_upper_case_but_not_colons() {
    let server = KopiaServer::start();
    let connect = |name: &str, fingerprint: &str| {
        let args = connect_args(&server.url, Some(fingerprint), ALICE, &[]);
        server.client(name, "alice-pw").run(&as_refs(&args))
    };

    let upper = connect("upper", &server.fingerprint.to_uppercase());
    assert_eq!(upper.code, Some(0), "{upper:?}");

    let pairs: Vec<&str> = (0..server.fingerprint.len())
        .step_by(2)
        .map(|i| &server.fingerprint[i..i + 2])
        .collect();
    let colons = connect("colons", &pairs.join(":"));
    assert_eq!(colons.code, Some(1), "{colons:?}");
    assert!(
        colons.stderr.contains("can't find certificate matching"),
        "{colons:?}"
    );
}

/// Connecting with the wrong fingerprint names both the pinned and the served one.
/// Kopiur can show the user exactly what to compare.
#[test]
fn wrong_fingerprint_is_refused() {
    let server = KopiaServer::start();
    let args = connect_args(&server.url, Some(PINNED_FINGERPRINT), ALICE, &[]);
    let out = server
        .client("wrong-pin", "alice-pw")
        .fails(&as_refs(&args));
    golden::assert_stderr(&server, "connect_wrong_fingerprint.txt", &out.stderr, &[]);
}

/// The pin is re-checked on every command, so a server that comes back with a new
/// certificate cuts off clients that were already connected. A hosted server must keep
/// its certificate across restarts.
#[test]
fn changed_certificate_breaks_connected_clients() {
    let before = KopiaServer::start();
    let alice = before.login(ALICE);
    let after = KopiaServer::start();
    alice.repoint(&after.url);

    let out = alice.fails(&["snapshot", "list", "--all", "--json"]);
    golden::assert_stderr(
        &after,
        "open_changed_certificate.txt",
        &out.stderr,
        &[(&before.fingerprint, PINNED_FINGERPRINT)],
    );
}

/// Without a fingerprint, kopia verifies the certificate against the trust roots, and
/// `SSL_CERT_FILE` adds a custom one. The setting is not stored in kopia's config, so
/// every later command needs the variable too: it belongs in the process environment,
/// not only on the connect call.
#[test]
fn ssl_cert_file_supplies_a_custom_ca_for_every_command() {
    let server = KopiaServer::start();

    let untrusting = server.client("no-ca", "alice-pw");
    let refused = connect_by_ca(&server, &untrusting);
    assert_eq!(refused.code, Some(1), "{refused:?}");
    golden::assert_stderr(&server, "connect_untrusted_ca.txt", &refused.stderr, &[]);

    let trusted = trusting(&server, "with-ca");
    let connected = connect_by_ca(&server, &trusted);
    assert_eq!(connected.code, Some(0), "{connected:?}");
    assert_eq!(
        trusted.config()["apiServer"]["serverCertFingerprint"],
        json!("")
    );
    trusted.ok(&["snapshot", "list", "--all", "--json"]);

    let forgot = server
        .client("with-ca", "alice-pw")
        .fails(&["snapshot", "list", "--all", "--json"]);
    golden::assert_stderr(&server, "open_untrusted_ca.txt", &forgot.stderr, &[]);
}

/// Verification by CA also checks the address the client dialled against the names in the
/// certificate. A pinned fingerprint does not, which is why a pin works for a server
/// reached under a name its certificate never mentions.
#[test]
fn host_name_is_checked_by_ca_but_not_by_fingerprint() {
    let server = KopiaServer::start_as(Tls::GenerateFor("kopia.example.com"), &[], |_| {});

    let out = connect_by_ca(&server, &trusting(&server, "by-ca"));
    assert_eq!(out.code, Some(1), "{out:?}");
    golden::assert_stderr(&server, "connect_wrong_host_name.txt", &out.stderr, &[]);

    server.login(ALICE);
}

/// `--tls-generate-cert` refuses to start when the certificate file already exists, so it
/// can only be passed on the very first start of a server with persistent storage.
#[test]
fn generating_over_an_existing_certificate_fails() {
    let server = KopiaServer::start();
    let out = server.admin.fails(&[
        "server",
        "start",
        "--address=127.0.0.1:0",
        "--tls-generate-cert",
        "--tls-cert-file",
        &path_str(&server.cert_path()),
        "--tls-key-file",
        &server.path("key.pem"),
    ]);
    golden::assert_stderr(&server, "start_certificate_exists.txt", &out.stderr, &[]);
}
