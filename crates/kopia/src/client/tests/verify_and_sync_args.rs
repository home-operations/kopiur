//! Verify and `repository sync-to` args, the sync env overlay, and the
//! direct credential env names per backend.

use super::*;

#[test]
fn verify_args_builds_flags() {
    assert_eq!(
        verify_args(&VerifyOptions::default()),
        vec!["snapshot", "verify"]
    );
    let opts = VerifyOptions {
        sources: vec!["app-config@app:/pvc/app-config".into()],
        verify_files_percent: Some(10),
        max_errors: Some(3),
        parallel: Some(8),
        file_parallelism: None,
        file_queue_length: None,
    };
    assert_eq!(
        verify_args(&opts),
        vec![
            "snapshot",
            "verify",
            // `--sources` scopes the verify to one policy's identity (issue #250);
            // emitted first, in kopia's `snapshot verify --help` flag order.
            "--sources",
            "app-config@app:/pvc/app-config",
            "--verify-files-percent",
            "10",
            "--max-errors",
            "3",
            "--parallel",
            "8"
        ]
    );

    // The two new knobs (M3 / issue #216 category sweep) — each independently absent
    // by default, and both emitted in kopia's `snapshot verify --help` order when set.
    let opts_full = VerifyOptions {
        // Empty `sources` (the default) must NOT emit `--sources`, even when
        // other flags are set — the whole-repository verify is still reachable.
        sources: vec![],
        verify_files_percent: None,
        max_errors: Some(1),
        parallel: Some(2),
        file_parallelism: Some(4),
        file_queue_length: Some(100),
    };
    assert_eq!(
        verify_args(&opts_full),
        vec![
            "snapshot",
            "verify",
            "--max-errors",
            "1",
            "--parallel",
            "2",
            "--file-parallelism",
            "4",
            "--file-queue-length",
            "100"
        ]
    );
}

#[test]
fn direct_credential_env_names_per_backend() {
    let s3 = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    assert_eq!(
        s3.direct_credential_env_names(),
        &[
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN"
        ]
    );
    // Ambient-chain hints are NOT listed (they belong to the pod SA, not a Secret).
    assert!(
        !s3.direct_credential_env_names()
            .contains(&"AWS_WEB_IDENTITY_TOKEN_FILE")
    );

    let b2 = ConnectSpec::B2 {
        bucket: "b".into(),
        prefix: None,
    };
    assert_eq!(b2.direct_credential_env_names(), &["B2_KEY_ID", "B2_KEY"]);

    // File-delivered and credential-free backends read no direct credential env var.
    let gcs = ConnectSpec::Gcs {
        bucket: "b".into(),
        prefix: None,
        credentials_file: None,
    };
    assert!(gcs.direct_credential_env_names().is_empty());
    let fs = ConnectSpec::Filesystem {
        path: "/repo".into(),
    };
    assert!(fs.direct_credential_env_names().is_empty());
}

#[test]
fn sync_to_args_builds_destination_and_flags() {
    // ADR-0005 §13(d) / issue #216: destination backend args + tuning flags.
    // All-`None`/`false` opts must yield EXACTLY today's argv (no dormant knob
    // sneaks a flag in when nothing was configured).
    let dest = ConnectSpec::S3 {
        bucket: "mirror".into(),
        endpoint: Some("https://offsite".into()),
        prefix: None,
        region: Some("us-east-1".into()),
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    assert_eq!(
        sync_to_args(&dest, &SyncToOptions::default()),
        vec![
            "repository",
            "sync-to",
            "s3",
            "--bucket",
            "mirror",
            "--endpoint",
            "https://offsite",
            "--region",
            "us-east-1",
        ]
    );
    // No `must-exist`/`times`/`update` flag at all when unset.
    assert!(
        !sync_to_args(&dest, &SyncToOptions::default())
            .iter()
            .any(|a| a.contains("must-exist") || a.contains("times") || a.contains("update"))
    );
    // delete_extra appends --delete (a true mirror).
    let fs = ConnectSpec::Filesystem {
        path: "/mirror".into(),
    };
    assert_eq!(
        sync_to_args(
            &fs,
            &SyncToOptions {
                delete_extra: true,
                ..Default::default()
            }
        ),
        vec![
            "repository",
            "sync-to",
            "filesystem",
            "--path",
            "/mirror",
            "--delete"
        ]
    );
}

#[test]
fn sync_to_args_builds_parallel_and_tristates_and_speeds() {
    // #216: --parallel is the headline fix; the tri-states use the SAME
    // --no-* negated form as `snapshot restore` (push_tristate), not the
    // `policy set` `--flag=false` grammar.
    let fs = ConnectSpec::Filesystem {
        path: "/mirror".into(),
    };
    let opts = SyncToOptions {
        parallel: Some(8),
        delete_extra: false,
        must_exist: Some(false),
        times: Some(true),
        update: Some(false),
        max_download_speed_bytes_per_second: Some(1_000_000),
        max_upload_speed_bytes_per_second: Some(500_000),
    };
    assert_eq!(
        sync_to_args(&fs, &opts),
        vec![
            "repository",
            "sync-to",
            "filesystem",
            "--path",
            "/mirror",
            "--parallel",
            "8",
            "--no-must-exist",
            "--times",
            "--no-update",
            "--max-download-speed",
            "1000000",
            "--max-upload-speed",
            "500000",
        ]
    );
    // The `Some(true)` form emits the bare (non-negated) flag.
    assert!(
        sync_to_args(
            &fs,
            &SyncToOptions {
                must_exist: Some(true),
                ..Default::default()
            }
        )
        .contains(&"--must-exist".to_string())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sync_to_env_overlay_sets_destination_and_unsets_source_only_vars() {
    // A shim standing in for `kopia`: it records the two credential env vars it was
    // spawned with, then exits 0 (a successful sync-to).
    let dir = std::env::temp_dir().join(format!("kopiur-syncenv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let shim = dir.join("kopia");
    let out = dir.join("env.out");
    crate::testutil::write_executable(
        &shim,
        "#!/bin/sh\necho \"KEY=${AWS_ACCESS_KEY_ID:-<unset>} TOKEN=${AWS_SESSION_TOKEN:-<unset>}\" > \"$KOPIUR_SYNCENV_OUT\"\nexit 0\n",
    );

    // Source credentials arrive as common_env (as they do in the mover pod).
    let client = KopiaClient::builder()
        .binary(&shim)
        .env("AWS_ACCESS_KEY_ID", "source-key")
        .env("AWS_SESSION_TOKEN", "source-token")
        .env("KOPIUR_SYNCENV_OUT", out.to_str().unwrap())
        .build();
    let session = DirectClient::assume_connected(&client);
    let dest = ConnectSpec::Filesystem {
        path: "/mirror".into(),
    };

    // No overlay → the source credentials pass through unchanged.
    session
        .repository_sync_to(&dest, &SyncToOptions::default())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&out).unwrap().trim(),
        "KEY=source-key TOKEN=source-token"
    );

    // Overlay → the destination key replaces the source's, and the session token
    // (which the destination does not set) is unset so it can't leak.
    let overlay = BTreeMap::from([
        (
            "AWS_ACCESS_KEY_ID".to_string(),
            Some("dest-key".to_string()),
        ),
        ("AWS_SESSION_TOKEN".to_string(), None),
    ]);
    session
        .repository_sync_to_with_env(&dest, &SyncToOptions::default(), &overlay)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&out).unwrap().trim(),
        "KEY=dest-key TOKEN=<unset>"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
