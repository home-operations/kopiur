//! Connect args (read-only / persisted credentials), the client read-only
//! flag, and `server start` args.

use super::*;

#[test]
fn connect_args_appends_readonly_only_for_readonly_connects() {
    let spec = ConnectSpec::Filesystem {
        path: PathBuf::from("/repo"),
    };
    // Read-write (every mover but browse): NO --readonly anywhere.
    assert_eq!(
        connect_args(
            &spec,
            CacheTuning::default(),
            Access::ReadWrite,
            ConnectOptions::default()
        ),
        vec!["repository", "connect", "filesystem", "--path", "/repo"]
    );
    // Read-only (browse sessions): --readonly appended after backend+cache args.
    assert_eq!(
        connect_args(
            &spec,
            CacheTuning::default(),
            Access::ReadOnly,
            ConnectOptions::default()
        ),
        vec![
            "repository",
            "connect",
            "filesystem",
            "--path",
            "/repo",
            "--readonly"
        ]
    );
    // Cache tuning args still precede the flag.
    let tuned = connect_args(
        &spec,
        CacheTuning {
            content_cache_size_mb: Some(100),
            metadata_cache_size_mb: None,
        },
        Access::ReadOnly,
        ConnectOptions::default(),
    );
    assert_eq!(
        tuned.last().map(String::as_str),
        Some("--readonly"),
        "{tuned:?}"
    );
    assert!(tuned.iter().any(|a| a == "--content-cache-size-mb"));
}

#[test]
fn connect_args_matrix_access_by_persist_credentials() {
    // The full 2×2 matrix, exact argv each.
    let spec = ConnectSpec::Filesystem {
        path: PathBuf::from("/repo"),
    };
    let base = vec!["repository", "connect", "filesystem", "--path", "/repo"];
    let cases = [
        (Access::ReadWrite, false, vec![]),
        (Access::ReadOnly, false, vec!["--readonly"]),
        (Access::ReadWrite, true, vec!["--persist-credentials"]),
        // --readonly precedes --persist-credentials (stable order).
        (
            Access::ReadOnly,
            true,
            vec!["--readonly", "--persist-credentials"],
        ),
    ];
    for (access, persist_credentials, tail) in cases {
        let mut want = base.clone();
        want.extend(tail);
        assert_eq!(
            connect_args(
                &spec,
                CacheTuning::default(),
                access,
                ConnectOptions {
                    persist_credentials
                }
            ),
            want,
            "access={access:?} persist_credentials={persist_credentials}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn set_client_read_only_emits_the_matching_polarity_flag() {
    // `repository_set_client_read_only` builds argv only — no parsing — so the
    // assertion has to be on what the process is actually SPAWNED with. A shim
    // standing in for `kopia` appends its argv to a file (issue #374).
    let dir = std::env::temp_dir().join(format!("kopiur-setclient-{}", std::process::id()));
    // The shim APPENDS, so a leftover argv.out from an earlier run in the same
    // process-id directory would prepend phantom lines. Start from nothing.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shim = dir.join("kopia");
    let out = dir.join("argv.out");
    crate::testutil::write_executable(
        &shim,
        "#!/bin/sh\necho \"$@\" >> \"$KOPIUR_SETCLIENT_OUT\"\nexit 0\n",
    );

    let client = KopiaClient::builder()
        .binary(&shim)
        .env("KOPIUR_SETCLIENT_OUT", out.to_str().unwrap())
        .build();
    let session = DirectClient::assume_connected(&client);

    // Both polarities: `true` parks the config read-only, `false` opens the
    // flip window. kopia spells these as two distinct flags, not a negation of
    // one — passing the wrong one silently leaves the bit where it was.
    session
        .repository_set_client_read_only(false)
        .await
        .unwrap();
    session.repository_set_client_read_only(true).await.unwrap();

    let lines: Vec<String> = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .map(|l| l.trim().to_string())
        .collect();
    // `--no-auto-maintenance` is the unconditional common arg every invocation
    // carries; asserting the whole argv keeps it honest rather than substring-matching.
    assert_eq!(
        lines,
        vec![
            "repository set-client --read-write --no-auto-maintenance",
            "repository set-client --read-only --no-auto-maintenance",
        ]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn server_start_args_password_mode() {
    let spec = ServerStartSpec {
        address: "0.0.0.0:51515".into(),
        auth: ServerAuthMode::Password {
            username: "kopia".into(),
        },
        ui: true,
    };
    assert_eq!(
        server_start_args(&spec),
        vec![
            "server",
            "start",
            "--address",
            "0.0.0.0:51515",
            "--insecure",
            "--ui",
            "--server-username",
            "kopia",
        ]
    );
    // The password is NEVER in the pure builder output.
    assert!(
        !server_start_args(&spec)
            .iter()
            .any(|a| a.contains("password"))
    );
}

#[test]
fn server_start_args_no_auth_mode() {
    let spec = ServerStartSpec {
        address: "0.0.0.0:8080".into(),
        auth: ServerAuthMode::None,
        ui: false,
    };
    // No --ui when disabled; no-auth emits --without-password (with --insecure)
    // plus kopia 0.23's escape hatch for binding a non-loopback address.
    assert_eq!(
        server_start_args(&spec),
        vec![
            "server",
            "start",
            "--address",
            "0.0.0.0:8080",
            "--insecure",
            "--without-password",
            "--allow-extremely-dangerous-unauthenticated-server-on-the-network",
        ]
    );
}

#[test]
fn server_start_args_always_insecure() {
    // --insecure (no-TLS) is required in EVERY mode.
    for auth in [
        ServerAuthMode::None,
        ServerAuthMode::Password {
            username: "u".into(),
        },
    ] {
        let spec = ServerStartSpec {
            address: "0.0.0.0:51515".into(),
            auth,
            ui: true,
        };
        assert!(server_start_args(&spec).iter().any(|a| a == "--insecure"));
    }
}

/// `server start` exec()s `std_command`, so it shares the env/argv policy of
/// every other runner: common env set, builder unsets applied AFTER it (a key
/// both set and removed ends up unset), caller args, then common args.
#[test]
fn std_command_applies_env_unsets_and_common_args_in_order() {
    let client = KopiaClient::builder()
        .binary("/bin/kopia-test")
        .env("KOPIA_PASSWORD", "pw")
        .env("AWS_SESSION_TOKEN", "stale")
        .env_remove("AWS_SESSION_TOKEN")
        .common_arg("--no-check-for-updates")
        .build();
    let cmd = client
        .runner
        .std_command(&plain(&["server".to_string(), "start".to_string()]));

    assert_eq!(cmd.get_program(), "/bin/kopia-test");
    let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        [
            "server",
            "start",
            "--no-check-for-updates",
            "--no-auto-maintenance"
        ]
    );
    let envs: BTreeMap<&std::ffi::OsStr, Option<&std::ffi::OsStr>> = cmd.get_envs().collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("KOPIA_PASSWORD")),
        Some(&Some(std::ffi::OsStr::new("pw")))
    );
    assert_eq!(
        envs.get(std::ffi::OsStr::new("AWS_SESSION_TOKEN")),
        Some(&None),
        "a builder unset must win over a set of the same key"
    );
}
