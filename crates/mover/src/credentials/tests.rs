use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

// `std::env::set_var` is process-global; serialize the env-mutating tests.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn tmp() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kopiur-creds-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn sftp(keyfile: Option<String>, known_hosts: Option<String>) -> ConnectSpec {
    ConnectSpec::Sftp {
        host: "h".into(),
        path: "/r".into(),
        port: None,
        username: Some("u".into()),
        keyfile,
        known_hosts,
    }
}

#[test]
fn sftp_materializes_key_and_known_hosts_at_0600() {
    let _g = ENV_LOCK.lock().unwrap();
    let dir = tmp();
    // SAFETY: guarded by ENV_LOCK; no other thread reads env concurrently.
    unsafe {
        std::env::set_var(SFTP_KEY_DATA_ENV, "PRIVATE-KEY-DATA");
        std::env::set_var(SFTP_KNOWN_HOSTS_ENV, "nas.lan ssh-ed25519 AAAA");
    }
    let mut spec = sftp(None, None);
    materialize(&mut spec, &dir).expect("materialize sftp");
    match &spec {
        ConnectSpec::Sftp {
            keyfile: Some(kf),
            known_hosts: Some(kh),
            ..
        } => {
            assert_eq!(std::fs::read_to_string(kf).unwrap(), "PRIVATE-KEY-DATA");
            assert_eq!(
                std::fs::read_to_string(kh).unwrap(),
                "nas.lan ssh-ed25519 AAAA"
            );
            let mode = std::fs::metadata(kf).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "private key must be 0600, got {mode:o}");
        }
        other => panic!("expected materialized sftp paths, got {other:?}"),
    }
    unsafe {
        std::env::remove_var(SFTP_KEY_DATA_ENV);
        std::env::remove_var(SFTP_KNOWN_HOSTS_ENV);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sftp_without_env_leaves_fields_none() {
    let _g = ENV_LOCK.lock().unwrap();
    // Ensure the env is clear for this backend.
    unsafe {
        std::env::remove_var(SFTP_KEY_DATA_ENV);
        std::env::remove_var(SFTP_KNOWN_HOSTS_ENV);
    }
    let dir = tmp();
    let mut spec = sftp(None, None);
    materialize(&mut spec, &dir).expect("materialize sftp (no env)");
    assert!(
        matches!(
            spec,
            ConnectSpec::Sftp {
                keyfile: None,
                known_hosts: None,
                ..
            }
        ),
        "no env ⇒ no files, fields stay None"
    );
    // Nothing should have been created.
    assert!(!dir.join(SFTP_KEY_FILE).exists());
}

#[test]
fn gcs_materializes_credentials_file() {
    let _g = ENV_LOCK.lock().unwrap();
    let dir = tmp();
    unsafe { std::env::set_var(GCS_CREDENTIALS_ENV, "{\"type\":\"service_account\"}") };
    let mut spec = ConnectSpec::Gcs {
        bucket: "b".into(),
        prefix: None,
        credentials_file: None,
    };
    materialize(&mut spec, &dir).expect("materialize gcs");
    match &spec {
        ConnectSpec::Gcs {
            credentials_file: Some(p),
            ..
        } => assert_eq!(
            std::fs::read_to_string(p).unwrap(),
            "{\"type\":\"service_account\"}"
        ),
        other => panic!("expected gcs credentials_file, got {other:?}"),
    }
    unsafe { std::env::remove_var(GCS_CREDENTIALS_ENV) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rclone_materializes_config_file() {
    let _g = ENV_LOCK.lock().unwrap();
    let dir = tmp();
    unsafe { std::env::set_var(RCLONE_CONFIG_ENV, "[remote]\ntype = s3\n") };
    let mut spec = ConnectSpec::Rclone {
        remote_path: "remote:bucket".into(),
        config_file: None,
        startup_timeout: None,
    };
    materialize(&mut spec, &dir).expect("materialize rclone");
    match &spec {
        ConnectSpec::Rclone {
            config_file: Some(p),
            ..
        } => assert_eq!(std::fs::read_to_string(p).unwrap(), "[remote]\ntype = s3\n"),
        other => panic!("expected rclone config_file, got {other:?}"),
    }
    unsafe { std::env::remove_var(RCLONE_CONFIG_ENV) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gdrive_materializes_credentials_file() {
    let _g = ENV_LOCK.lock().unwrap();
    let dir = tmp();
    unsafe { std::env::set_var(GDRIVE_CREDENTIALS_ENV, "{\"type\":\"service_account\"}") };
    let mut spec = ConnectSpec::Gdrive {
        folder_id: "fid".into(),
        credentials_file: None,
    };
    materialize(&mut spec, &dir).expect("materialize gdrive");
    match &spec {
        ConnectSpec::Gdrive {
            credentials_file: Some(p),
            ..
        } => {
            assert_eq!(
                std::fs::read_to_string(p).unwrap(),
                "{\"type\":\"service_account\"}"
            );
            let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "credential file must be 0600, got {mode:o}");
        }
        other => panic!("expected gdrive credentials_file, got {other:?}"),
    }
    unsafe { std::env::remove_var(GDRIVE_CREDENTIALS_ENV) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn materialize_with_reads_a_caller_map_not_the_process_env() {
    // The --local CLI path passes the Secret's data as a map; the process
    // env must be irrelevant (no env mutation on a user's workstation).
    let _g = ENV_LOCK.lock().unwrap();
    unsafe {
        std::env::remove_var(SFTP_KEY_DATA_ENV);
        std::env::remove_var(SFTP_KNOWN_HOSTS_ENV);
    }
    let dir = tmp();
    let map = std::collections::BTreeMap::from([(
        SFTP_KEY_DATA_ENV.to_string(),
        "MAP-KEY-DATA".to_string(),
    )]);
    let mut spec = sftp(None, None);
    materialize_with(&mut spec, &dir, &|k| map.get(k).cloned()).expect("materialize_with");
    match &spec {
        ConnectSpec::Sftp {
            keyfile: Some(kf),
            known_hosts: None,
            ..
        } => {
            assert_eq!(std::fs::read_to_string(kf).unwrap(), "MAP-KEY-DATA");
            let mode = std::fs::metadata(kf).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "credential file must be 0600, got {mode:o}");
        }
        other => panic!("expected map-materialized keyfile only, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn env_only_backend_is_a_noop() {
    let _g = ENV_LOCK.lock().unwrap();
    let dir = tmp();
    let mut spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    };
    materialize(&mut spec, &dir).expect("materialize s3");
    // No staging dir created for an env-only backend.
    assert!(!dir.exists(), "env-only backend must not create files");
}

#[test]
fn ambient_aws_hints_detected_from_any_injected_env() {
    // Each cloud-webhook hint alone counts; absence (or empty values) does not.
    for hint in AMBIENT_AWS_HINT_ENVS {
        let lookup = move |k: &str| (k == *hint).then(|| "/var/run/secrets/token".to_string());
        assert!(ambient_aws_hints_present(&lookup), "{hint} must count");
    }
    assert!(!ambient_aws_hints_present(&|_| None));
    assert!(!ambient_aws_hints_present(&|_| Some(String::new())));
}

#[test]
fn ambient_s3_backend_is_still_a_file_noop() {
    let _g = ENV_LOCK.lock().unwrap();
    let dir = tmp();
    let mut spec = ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: true,
        root_ca_pem: None,
    };
    // Workload identity warns (no hints in this test env) but materializes
    // nothing — the credential is ambient, not a file.
    materialize(&mut spec, &dir).expect("materialize ambient s3");
    assert!(!dir.exists(), "ambient s3 must not create files");
}

fn s3() -> ConnectSpec {
    ConnectSpec::S3 {
        bucket: "b".into(),
        endpoint: None,
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        root_ca_pem: None,
    }
}

#[test]
fn dest_materialize_lookup_prefixes_creds_but_not_ambient_hints() {
    let env = BTreeMap::from([
        // The destination's own file cred is provided prefixed...
        (
            format!("{DEST_ENV_PREFIX}{SFTP_KEY_DATA_ENV}"),
            "DEST-KEY".to_string(),
        ),
        // ...while a same-named SOURCE cred sits unprefixed and must NOT be read.
        (SFTP_KEY_DATA_ENV.to_string(), "SOURCE-KEY".to_string()),
        // Ambient hints are pod-SA level and live unprefixed.
        (
            "AWS_WEB_IDENTITY_TOKEN_FILE".to_string(),
            "/var/run/token".to_string(),
        ),
    ]);
    let raw = |k: &str| env.get(k).cloned();

    // A credential key is read from the prefixed copy, never the source's.
    assert_eq!(
        dest_materialize_lookup(SFTP_KEY_DATA_ENV, &raw).as_deref(),
        Some("DEST-KEY")
    );
    // An ambient hint is read UNPREFIXED (it belongs to the pod SA).
    assert_eq!(
        dest_materialize_lookup("AWS_WEB_IDENTITY_TOKEN_FILE", &raw).as_deref(),
        Some("/var/run/token")
    );
}

#[test]
fn dest_env_overlay_sets_provided_creds_and_unsets_the_rest() {
    // Destination is S3 and provides only the key id + secret (no session token).
    let env = BTreeMap::from([
        (
            format!("{DEST_ENV_PREFIX}AWS_ACCESS_KEY_ID"),
            "dest-id".to_string(),
        ),
        (
            format!("{DEST_ENV_PREFIX}AWS_SECRET_ACCESS_KEY"),
            "dest-secret".to_string(),
        ),
    ]);
    let overlay = dest_env_overlay(&s3(), &|k| env.get(k).cloned());

    assert_eq!(
        overlay.get("AWS_ACCESS_KEY_ID"),
        Some(&Some("dest-id".to_string()))
    );
    assert_eq!(
        overlay.get("AWS_SECRET_ACCESS_KEY"),
        Some(&Some("dest-secret".to_string()))
    );
    // The session token the destination didn't set is unset (None), so a stale
    // source AWS_SESSION_TOKEN cannot leak into the destination auth.
    assert_eq!(overlay.get("AWS_SESSION_TOKEN"), Some(&None));
}

#[test]
fn the_dest_wrappers_are_byte_compatible_with_the_prefixed_cores() {
    // #380 generalized `dest_materialize_lookup`/`dest_env_overlay` into
    // prefix-parameterized cores. The replication path must be unchanged by
    // that refactor, so pin the wrappers against the cores directly rather
    // than trusting the one-line bodies.
    let env = BTreeMap::from([
        (
            format!("{DEST_ENV_PREFIX}AWS_ACCESS_KEY_ID"),
            "dest-id".to_string(),
        ),
        (
            format!("{DEST_ENV_PREFIX}{SFTP_KEY_DATA_ENV}"),
            "DEST-KEY".to_string(),
        ),
        (
            "AWS_WEB_IDENTITY_TOKEN_FILE".to_string(),
            "/var/run/token".to_string(),
        ),
    ]);
    let raw = |k: &str| env.get(k).cloned();
    for key in [
        SFTP_KEY_DATA_ENV,
        "AWS_ACCESS_KEY_ID",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
    ] {
        assert_eq!(
            dest_materialize_lookup(key, &raw),
            prefixed_materialize_lookup(DEST_ENV_PREFIX, key, &raw),
            "{key}"
        );
    }
    assert_eq!(
        dest_env_overlay(&s3(), &raw),
        prefixed_env_overlay(DEST_ENV_PREFIX, &s3(), &raw)
    );
}

#[test]
fn seed_lookups_read_the_seed_prefix_and_never_this_repositorys_creds() {
    // A repository can be both a seed target and a replication source, so
    // the three credential sets in one seeding pod — this repository's
    // (plain), the seed source's (KOPIUR_SEED_) and any replication
    // destination's (KOPIUR_DEST_) — must not alias.
    let env = BTreeMap::from([
        (
            format!("{SEED_ENV_PREFIX}{SFTP_KEY_DATA_ENV}"),
            "SEED-KEY".to_string(),
        ),
        (
            format!("{DEST_ENV_PREFIX}{SFTP_KEY_DATA_ENV}"),
            "DEST-KEY".to_string(),
        ),
        (SFTP_KEY_DATA_ENV.to_string(), "LOCAL-KEY".to_string()),
        (
            "AWS_WEB_IDENTITY_TOKEN_FILE".to_string(),
            "/var/run/token".to_string(),
        ),
    ]);
    let raw = |k: &str| env.get(k).cloned();
    assert_eq!(
        seed_materialize_lookup(SFTP_KEY_DATA_ENV, &raw).as_deref(),
        Some("SEED-KEY")
    );
    // Ambient hints stay unprefixed here too: they belong to the pod's
    // ServiceAccount, not to any credential Secret.
    assert_eq!(
        seed_materialize_lookup("AWS_WEB_IDENTITY_TOKEN_FILE", &raw).as_deref(),
        Some("/var/run/token")
    );
}

#[test]
fn the_seed_overlay_and_its_plain_inverse_swap_the_two_credential_sets() {
    // A blob seed is the mirror image of replication: the CONNECTED side is
    // the seed source (dressed at the client level with KOPIUR_SEED_), and
    // the sync-to writes into THIS repository, whose plain credentials the
    // per-invocation overlay restores. Both overlays must also UNSET what
    // their side does not provide, or the other side's key silently
    // authenticates the wrong repository.
    let env = BTreeMap::from([
        (
            format!("{SEED_ENV_PREFIX}AWS_ACCESS_KEY_ID"),
            "seed-id".to_string(),
        ),
        (
            format!("{SEED_ENV_PREFIX}AWS_SECRET_ACCESS_KEY"),
            "seed-secret".to_string(),
        ),
        ("AWS_ACCESS_KEY_ID".to_string(), "local-id".to_string()),
        (
            "AWS_SECRET_ACCESS_KEY".to_string(),
            "local-secret".to_string(),
        ),
        // Only THIS repository carries a session token.
        ("AWS_SESSION_TOKEN".to_string(), "local-token".to_string()),
    ]);
    let raw = |k: &str| env.get(k).cloned();

    let seed = seed_env_overlay(&s3(), &raw);
    assert_eq!(
        seed.get("AWS_ACCESS_KEY_ID"),
        Some(&Some("seed-id".to_string()))
    );
    // The seed source provides no session token, so this repository's is
    // UNSET for the source connect rather than leaking into it.
    assert_eq!(seed.get("AWS_SESSION_TOKEN"), Some(&None));

    let plain = plain_env_overlay(&s3(), &raw);
    assert_eq!(
        plain.get("AWS_ACCESS_KEY_ID"),
        Some(&Some("local-id".to_string()))
    );
    assert_eq!(
        plain.get("AWS_SESSION_TOKEN"),
        Some(&Some("local-token".to_string()))
    );
    // The two overlays cover exactly the same env names — that is what makes
    // the inversion total: every name the seed connect overrode is restored
    // (or explicitly unset) for the sync-to.
    assert_eq!(
        seed.keys().collect::<Vec<_>>(),
        plain.keys().collect::<Vec<_>>()
    );
}

#[test]
fn every_prefixed_overlay_is_empty_for_a_file_based_backend() {
    // SFTP/GCS/rclone credentials become FILES on argv, not env vars, so
    // there is nothing for any overlay to set — the staging dir separation
    // is what keeps those apart instead.
    for overlay in [
        seed_env_overlay(&sftp(None, None), &|_| None),
        plain_env_overlay(&sftp(None, None), &|_| None),
    ] {
        assert!(overlay.is_empty());
    }
}

#[test]
fn dest_env_overlay_is_empty_for_file_based_backends() {
    // GCS/SFTP deliver via a materialized file, not a direct env var.
    let overlay = dest_env_overlay(&sftp(None, None), &|_| None);
    assert!(overlay.is_empty());
}
