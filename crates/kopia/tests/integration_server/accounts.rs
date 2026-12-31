//! User accounts: creating them, when changes take effect, and which credentials
//! `server start` reads from its environment.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::fixture::{ALICE, BOB, Client, KopiaServer, Tls, as_refs, poll};
use crate::golden;

const CAROL: &str = "carol@home";

/// Generous, because it only bounds a failure: after a refresh the first try succeeds.
const AFTER_REFRESH: Duration = Duration::from_secs(40);

fn can_list(client: &Client) -> bool {
    client.run(&["snapshot", "list", "--json"]).code == Some(0)
}

/// `server users hash-password` prints a hash that `user add --user-password-hash`
/// accepts, and the plain password logs in. An account can be provisioned without the
/// password appearing in the argv of the process that writes it. Hashing is salted, so
/// comparing hashes cannot tell whether a password changed.
#[test]
fn account_can_be_created_from_a_password_hash() {
    let hash = |admin: &Client| {
        let args = [
            "server",
            "users",
            "hash-password",
            "--user-password=carol-pw",
        ];
        admin.ok(&args).stdout.trim().to_string()
    };
    let server = KopiaServer::start_with(|admin| {
        let (first, second) = (hash(admin), hash(admin));
        assert_ne!(first, second);
        let flag = format!("--user-password-hash={first}");
        admin.ok(&["server", "user", "add", CAROL, &flag]);
    });
    server.login(CAROL);
}

/// `user add` refuses an existing account and `user set` refuses a missing one, so neither
/// is an upsert: provisioning has to look first. The listing returns password hashes, so
/// its output is sensitive.
#[test]
fn add_and_set_are_not_upserts() {
    let server = KopiaServer::start();
    let admin = &server.admin;

    let out = admin.fails(&["server", "user", "add", ALICE, "--user-password=x"]);
    golden::assert_stderr(&server, "user_add_exists.txt", &out.stderr, &[]);
    admin.ok(&["server", "user", "set", ALICE, "--user-password=x"]);
    let missing = admin.fails(&["server", "user", "set", CAROL, "--user-password=x"]);
    golden::assert_stderr(&server, "user_set_missing.txt", &missing.stderr, &[]);

    let users = admin.ok(&["server", "user", "list", "--json"]).json();
    let names: Vec<_> = users.as_array().expect("array").iter().collect();
    assert_eq!(names.len(), 2);
    assert!(names.iter().all(|u| u["passwordHash"].is_string()));
}

/// Changes written straight to the repository reach a running server through
/// `server refresh`, and then at once: new accounts, new ACL rules and new snapshots.
///
/// Before the refresh this watches for 5 seconds and only prints whether anything became
/// visible; how long kopia takes on its own is not asserted. kopia itself announces 5 to
/// 10 minutes for accounts. Whoever provisions accounts, or writes snapshots next
/// to a server, has to refresh it.
#[test]
fn refresh_publishes_accounts_rules_and_snapshots() {
    let server = KopiaServer::start();
    let source = server.source();
    let bob = server.login(BOB);
    let admin = &server.admin;
    admin.ok(&["server", "user", "add", CAROL, "--user-password=carol-pw"]);
    admin.snapshot(&source, "app@ns:/data");
    admin.ok(&[
        "server",
        "acl",
        "add",
        "--user",
        BOB,
        "--access=READ",
        "--target=type=snapshot",
    ]);

    let carol = server.client("carol", "carol-pw");
    let connect = server.connect_args(CAROL, &[]);
    let mut carol_logs_in = || carol.run(&as_refs(&connect)).code == Some(0);
    let mut bob_sees_it = || bob.identities(&["--all"]) == ["app@ns:/data"];

    let unprompted = poll(Duration::from_secs(5), || carol_logs_in() || bob_sees_it());
    println!("visible without a refresh after: {unprompted:?} (None: not within 5s)");

    server.refresh();
    let login = poll(AFTER_REFRESH, &mut carol_logs_in).expect("login after refresh");
    let rule = poll(AFTER_REFRESH, &mut bob_sees_it).expect("rule and snapshot after refresh");
    println!("after a refresh: login {login:?}, rule and snapshot {rule:?}");
}

/// A rotated password and a deleted account also take effect on refresh, and the old
/// credentials stop working then. Until that refresh the old ones keep working, so
/// deleting an account is not a revocation by itself.
#[test]
fn refresh_revokes_old_credentials() {
    let server = KopiaServer::start();
    let old = server.login(ALICE);
    let new = old.with_password("rotated-pw");

    let flag = "--user-password=rotated-pw";
    server.admin.ok(&["server", "user", "set", ALICE, flag]);
    assert!(can_list(&old), "the old password outlives the change");
    server.refresh();
    poll(AFTER_REFRESH, || can_list(&new)).expect("new password works");
    poll(AFTER_REFRESH, || !can_list(&old)).expect("old password is refused");

    server.admin.ok(&["server", "user", "delete", ALICE]);
    assert!(can_list(&new), "the account outlives its deletion");
    server.refresh();
    poll(AFTER_REFRESH, || !can_list(&new)).expect("deleted account is refused");
}

/// The default rules let a login change its OWN password through the server. Other accounts
/// are hidden from it and read as `user not found`. A password Kopiur generated for a hosted server can therefore
/// drift from its Secret without anyone touching the cluster.
#[test]
fn login_can_change_its_own_password() {
    let server = KopiaServer::start();
    let alice = server.login(ALICE);

    let other = alice.fails(&["server", "user", "set", BOB, "--user-password=x"]);
    assert!(
        other.stderr.contains("bob@home: user not found"),
        "{other:?}"
    );

    let flag = "--user-password=chosen-by-alice";
    alice.ok(&["server", "user", "set", ALICE, flag]);
    server.refresh();
    let changed = alice.with_password("chosen-by-alice");
    poll(AFTER_REFRESH, || can_list(&changed)).expect("the self-chosen password works");
    poll(AFTER_REFRESH, || !can_list(&alice)).expect("the provisioned one is refused");
}

/// Wrong control credentials are answered with a bare `401 Unauthorized`.
#[test]
fn refresh_needs_the_control_password() {
    let server = KopiaServer::start();
    let out = server
        .client("operator", "unused")
        .fails(&as_refs(&server.refresh_args("wrong")));
    golden::assert_stderr(&server, "refresh_unauthorized.txt", &out.stderr, &[]);
}

/// HTTP status of the web UI's front page for a basic-auth login.
fn ui_status(server: &KopiaServer, login: &str) -> u16 {
    let address = server.url.strip_prefix("http://").expect("plain HTTP");
    let mut stream = TcpStream::connect(address).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set timeout");
    let auth = BASE64.encode(login);
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {address}\r\nAuthorization: Basic {auth}\r\nConnection: close\r\n\r\n"
    )
    .expect("send request");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");
    let response = String::from_utf8_lossy(&response);
    let status = response.split_whitespace().nth(1).expect("status code");
    status.parse().expect("numeric status")
}

/// `server start` reads the web UI login from `KOPIA_SERVER_USERNAME` and
/// `KOPIA_SERVER_PASSWORD` by itself, so the password need not appear in its argv, where
/// anyone who can list processes sees it. A repository account is not a UI login.
#[test]
fn start_reads_the_ui_login_from_the_environment() {
    let env = [
        ("KOPIA_SERVER_USERNAME", "ui"),
        ("KOPIA_SERVER_PASSWORD", "ui-pw"),
    ];
    let server = KopiaServer::start_as(Tls::Off, &env, |_| {});
    assert_eq!(ui_status(&server, "ui:ui-pw"), 200);
    assert_eq!(ui_status(&server, "ui:wrong"), 401);
    assert_eq!(ui_status(&server, "alice@home:alice-pw"), 403);

    let without = KopiaServer::start_as(Tls::Off, &[], |_| {});
    assert_eq!(ui_status(&without, "ui:ui-pw"), 401);
}

/// `server refresh` reads its CONTROL credentials from the same two variables that give
/// `server start` its UI login. In a pod that sets them for the UI, a refresh without
/// explicit flags authenticates as the wrong user.
#[test]
fn refresh_reads_control_credentials_from_the_ui_variables() {
    let server = KopiaServer::start();
    let refresh = |user: &str, password: &str| {
        server
            .client("operator", "unused")
            .with_env("KOPIA_SERVER_ADDRESS", &server.url)
            .with_env("KOPIA_SERVER_CERT_FINGERPRINT", &server.fingerprint)
            .with_env("KOPIA_SERVER_USERNAME", user)
            .with_env("KOPIA_SERVER_PASSWORD", password)
            .run(&["server", "refresh"])
    };
    assert_eq!(refresh("control", "control-pw").code, Some(0));
    let ui = refresh("ui", "ui-pw");
    assert_eq!(ui.code, Some(1));
    assert!(ui.stderr.contains("401"), "{ui:?}");
    assert_eq!(ui.stdout, "");
}
