//! Logging in to a repository server: the argv, and which sessions read kopia's errors
//! as a server's.

use super::*;
use crate::testutil::shim;

fn server() -> ServerConnect {
    ServerConnect {
        url: "https://kopia.example.com:51515".into(),
        fingerprint: None,
        username: "kopiur".into(),
        hostname: "cluster-a".into(),
    }
}

#[test]
fn server_connect_args_render_every_field() {
    let base = [
        "repository",
        "connect",
        "server",
        "--url",
        "https://kopia.example.com:51515",
    ];
    let login = [
        "--override-username=kopiur",
        "--override-hostname=cluster-a",
    ];
    assert_eq!(
        server_connect_args(&server(), CacheTuning::default(), Access::ReadWrite),
        [&base[..], &login].concat()
    );

    let pinned = ServerConnect {
        fingerprint: Some("ab12".into()),
        ..server()
    };
    let cache = CacheTuning {
        content_cache_size_mb: Some(50),
        metadata_cache_size_mb: None,
    };
    assert_eq!(
        server_connect_args(&pinned, cache, Access::ReadOnly),
        [
            &base[..],
            &["--server-cert-fingerprint", "ab12"],
            &login,
            &["--content-cache-size-mb", "50", "--readonly"],
        ]
        .concat()
    );
}

/// The same refusal, seen by each kind of session.
#[tokio::test]
async fn only_server_sessions_refine_the_class() {
    let s = shim("#!/bin/sh\necho 'error putting manifest: access denied' 1>&2\nexit 1\n");
    let client = s.client();

    let connect = client
        .repository_connect_server(&server(), CacheTuning::default())
        .await
        .expect_err("the shim refuses");
    assert_eq!(connect.class(), KopiaErrorClass::ServerAccessDenied);
    let verb = ServerClient::assume_connected(&client)
        .snapshot_pin("k1", "keep")
        .await
        .expect_err("the shim refuses");
    assert_eq!(verb.class(), KopiaErrorClass::ServerAccessDenied);

    let spec = ConnectSpec::Filesystem {
        path: "/repo".into(),
    };
    let direct = client
        .repository_connect(&spec, CacheTuning::default())
        .await
        .expect_err("the shim refuses");
    assert_eq!(direct.class(), KopiaErrorClass::AccessDenied);
    let direct = s
        .session()
        .snapshot_pin("k1", "keep")
        .await
        .expect_err("the shim refuses");
    assert_eq!(direct.class(), KopiaErrorClass::AccessDenied);
}

/// A connect runs exactly one kopia command, and the session it returns keeps the
/// client's environment, which is what carries `SSL_CERT_FILE` to every later verb.
#[tokio::test]
async fn a_session_keeps_the_environment_it_connected_with() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let s = shim("#!/bin/sh\necho \"$SSL_CERT_FILE $1 $2\" >> \"$CALLS\"\n");
    let session = KopiaClient::builder()
        .binary(s.path())
        .env("SSL_CERT_FILE", "/ca.pem")
        .env("CALLS", log.display().to_string())
        .build()
        .repository_connect_server_readonly(&server(), CacheTuning::default())
        .await
        .expect("connect");
    session.snapshot_restore("k1", "/target").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "/ca.pem repository connect\n/ca.pem snapshot restore\n"
    );
}

/// The persisted-password probe differs from an ordinary status only in the password
/// kopia is given, so what it proves holds for the `snapshot migrate` that follows.
#[tokio::test]
async fn the_persisted_password_probe_only_withholds_the_password() {
    let s = shim(
        r#"#!/bin/sh
echo "pw=${KOPIA_PASSWORD:-unset} other=$OTHER argv=$*" 1>&2
exit 1
"#,
    );
    let client = KopiaClient::builder()
        .binary(s.path())
        .env("KOPIA_PASSWORD", SOURCE_PASSWORD)
        .env("OTHER", "kept")
        .build();
    let session = DirectReadClient::assume_connected(&client);
    let line = |err: KopiaError| err.stderr_tail().unwrap().to_string();
    let argv = "other=kept argv=repository status --json --no-auto-maintenance";
    assert_eq!(
        line(session.repository_status().await.unwrap_err()),
        format!("pw={SOURCE_PASSWORD} {argv}")
    );
    let probe = session.repository_status_with_persisted_password().await;
    assert_eq!(line(probe.unwrap_err()), format!("pw=unset {argv}"));
}

const SOURCE_PASSWORD: &str = "source-pw";
