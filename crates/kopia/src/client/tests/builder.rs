//! The client builder: binary default, auto-maintenance off, cache tuning,
//! and env removal at spawn.

use super::*;

#[test]
fn builder_defaults_binary() {
    let c = KopiaClient::builder().build();
    assert_eq!(c.binary(), &PathBuf::from("kopia"));
}

#[test]
fn builder_always_disables_auto_maintenance() {
    // kopia's hidden default-on `--auto-maintenance` opportunistically runs a
    // maintenance pass as a side effect of ops like `snapshot create`/`delete`/
    // `expire` — and, verified against the pinned kopia 0.23.1 binary, even a
    // bare `policy set` — whenever the connected identity is the repository's
    // designated maintenance owner. Only the Maintenance CR's explicit
    // `maintenance run` may trigger maintenance, so every `KopiaClient` must
    // carry `--no-auto-maintenance` regardless of what the caller configured.
    let c = KopiaClient::builder().build();
    assert!(
        c.common_args().iter().any(|a| a == "--no-auto-maintenance"),
        "{:?}",
        c.common_args()
    );

    // A caller's own common args survive alongside it.
    let c = KopiaClient::builder()
        .common_arg("--some-other-flag")
        .build();
    assert!(c.common_args().iter().any(|a| a == "--some-other-flag"));
    assert!(c.common_args().iter().any(|a| a == "--no-auto-maintenance"));
}

#[test]
fn cache_tuning_args_and_serde() {
    // Unset → no flags (kopia defaults).
    assert!(CacheTuning::default().is_unset());
    assert!(CacheTuning::default().args().is_empty());
    // Set budgets → stable content-then-metadata flag order.
    let t = CacheTuning {
        content_cache_size_mb: Some(8192),
        metadata_cache_size_mb: Some(2048),
    };
    assert!(!t.is_unset());
    assert_eq!(
        t.args(),
        vec![
            "--content-cache-size-mb",
            "8192",
            "--metadata-cache-size-mb",
            "2048",
        ]
    );
    // Only one set → only that flag.
    assert_eq!(
        CacheTuning {
            metadata_cache_size_mb: Some(512),
            ..Default::default()
        }
        .args(),
        vec!["--metadata-cache-size-mb", "512"]
    );
    // camelCase wire shape, round-trips, and omits unset fields.
    let json = serde_json::to_value(t).unwrap();
    assert_eq!(json["contentCacheSizeMb"], 8192);
    assert_eq!(json["metadataCacheSizeMb"], 2048);
    assert_eq!(
        serde_json::to_value(CacheTuning::default()).unwrap(),
        serde_json::json!({})
    );
    let back: CacheTuning = serde_json::from_value(json).unwrap();
    assert_eq!(back, t);
}

#[test]
fn builder_records_env_remove_keys() {
    // env_remove records keys to UNSET on every spawned command. A key both
    // set and removed stays recorded on both sides; the removal wins at spawn
    // (applied after common_env) — the spawn-level test below proves that.
    let c = KopiaClient::builder()
        .env("KOPIA_PASSWORD", "dest-pass")
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("KOPIA_PASSWORD")
        .build();
    assert!(c.common_env_remove().contains("AWS_SESSION_TOKEN"));
    assert!(c.common_env_remove().contains("KOPIA_PASSWORD"));
    assert_eq!(
        c.common_env().get("KOPIA_PASSWORD").map(String::as_str),
        Some("dest-pass")
    );
    // Default: nothing recorded.
    assert!(
        KopiaClient::builder()
            .build()
            .common_env_remove()
            .is_empty()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn env_remove_unsets_the_variable_at_spawn_even_when_env_set_it() {
    // A shim standing in for `kopia`: records the two env vars it was spawned
    // with, then exits 0. Same pattern as the sync-to overlay test above.
    let dir = std::env::temp_dir().join(format!("kopiur-envremove-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let shim = dir.join("kopia");
    let out = dir.join("env.out");
    crate::testutil::write_executable(
        &shim,
        "#!/bin/sh\necho \"PW=${KOPIA_PASSWORD:-<unset>} KEEP=${KOPIUR_KEEP_VAR:-<unset>}\" > \"$KOPIUR_ENVREMOVE_OUT\"\nexit 0\n",
    );

    // The removal must win over the builder's own env for the same key
    // (mirroring the overlay's `None` semantics), while other builder env
    // survives — this is how a dest-configured replication client keeps the
    // source KOPIA_PASSWORD structurally out of its subprocesses.
    let client = KopiaClient::builder()
        .binary(&shim)
        .env("KOPIA_PASSWORD", "must-not-leak")
        .env("KOPIUR_KEEP_VAR", "kept")
        .env("KOPIUR_ENVREMOVE_OUT", out.to_str().unwrap())
        .env_remove("KOPIA_PASSWORD")
        .build();
    client
        .runner
        .run_ok(&["repository".into(), "status".into()])
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&out).unwrap().trim(),
        "PW=<unset> KEEP=kept"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builder_defaults_check_for_updates_false() {
    // No client may phone GitHub: the builder applies the update-check switch
    // itself, so a call site that forgets it is still covered.
    let c = KopiaClient::builder().build();
    assert_eq!(
        c.common_env()
            .get(crate::env::CHECK_FOR_UPDATES_ENV)
            .map(String::as_str),
        Some("false")
    );
}

#[test]
fn explicit_env_overrides_default() {
    let c = KopiaClient::builder()
        .env(crate::env::CHECK_FOR_UPDATES_ENV, "true")
        .build();
    assert_eq!(
        c.common_env()
            .get(crate::env::CHECK_FOR_UPDATES_ENV)
            .map(String::as_str),
        Some("true")
    );
    // An explicit removal is honored too: no default is re-inserted.
    let c = KopiaClient::builder()
        .env_remove(crate::env::CHECK_FOR_UPDATES_ENV)
        .build();
    assert!(
        !c.common_env()
            .contains_key(crate::env::CHECK_FOR_UPDATES_ENV)
    );
    assert!(
        c.common_env_remove()
            .contains(crate::env::CHECK_FOR_UPDATES_ENV)
    );
}

/// `common_env` carries the repository password and storage credentials, so neither the
/// builder nor the client may print a value when something logs it with `{:?}`. The
/// variable names stay visible: they are what a reader debugging a pod needs.
#[test]
fn debug_output_never_contains_an_environment_value() {
    let builder = KopiaClient::builder()
        .env("KOPIA_PASSWORD", "hunter2")
        .env("AWS_SECRET_ACCESS_KEY", "s3-secret")
        .env_remove("AWS_SESSION_TOKEN");
    let client = builder.clone().build();
    for shown in [
        format!("{builder:?}"),
        format!("{client:?}"),
        format!("{client:#?}"),
    ] {
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("s3-secret"), "{shown}");
        assert!(shown.contains("KOPIA_PASSWORD"), "{shown}");
        assert!(shown.contains("AWS_SESSION_TOKEN"), "{shown}");
    }
}
