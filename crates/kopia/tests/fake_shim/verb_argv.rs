//! Verb and backend argv coverage: shims gate exit 0 on the expected argv;
//! the policy replace ordering (#681) and `policy show`.

use super::*;

// --- New verb / backend coverage. The shims gate exit 0 on the expected argv,
// so these double as wiring assertions against the real kopia 0.23 flag names. ---

#[tokio::test]
async fn connect_azure_backend_argv() {
    let s = argv_gate_shim("repository connect azure --container backups --prefix k/");
    let client = client_for(&s);
    client
        .repository_connect(
            &ConnectSpec::Azure {
                container: "backups".into(),
                storage_account: None,
                prefix: Some("k/".into()),
            },
            Default::default(),
        )
        .await
        .expect("azure connect argv must match");
}

#[tokio::test]
async fn connect_sftp_backend_argv() {
    let s =
        argv_gate_shim("repository connect sftp --host h --path /repo --port 2222 --username u");
    let client = client_for(&s);
    client
        .repository_connect(
            &ConnectSpec::Sftp {
                host: "h".into(),
                path: "/repo".into(),
                port: Some(2222),
                username: Some("u".into()),
                keyfile: None,
                known_hosts: None,
            },
            Default::default(),
        )
        .await
        .expect("sftp connect argv must match");
}

#[tokio::test]
async fn restore_with_options_passes_flags() {
    let s = argv_gate_shim(
        "snapshot restore snap1 /target --no-ignore-permission-errors --write-files-atomically",
    );
    let client = client_for(&s);
    client
        .snapshot_restore_with(
            "snap1",
            "/target",
            &RestoreOptions {
                ignore_permission_errors: Some(false),
                write_files_atomically: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("restore option flags must pass through");
}

#[tokio::test]
async fn snapshot_verify_passes_flags() {
    let s = argv_gate_shim("snapshot verify --verify-files-percent 5 --max-errors 0");
    let client = client_for(&s);
    client
        .snapshot_verify(&VerifyOptions {
            sources: vec![],
            verify_files_percent: Some(5),
            max_errors: Some(0),
            parallel: None,
            file_parallelism: None,
            file_queue_length: None,
        })
        .await
        .expect("verify flags must pass through");
}

#[tokio::test]
async fn snapshot_verify_passes_parallelism_flags() {
    // M3 (issue #216 category sweep): the two new tuning knobs must reach argv too.
    // Smoke-tested against the pinned kopia 0.23.1: `snapshot verify --parallel 2
    // --file-parallelism 4 --file-queue-length 100 --max-errors 1` is accepted;
    // `verify_args`'s own field order (max-errors, parallel, file-parallelism,
    // file-queue-length) is just as valid to kopia's kingpin parser.
    let s = argv_gate_shim(
        "snapshot verify --max-errors 1 --parallel 2 --file-parallelism 4 --file-queue-length 100",
    );
    let client = client_for(&s);
    client
        .snapshot_verify(&VerifyOptions {
            sources: vec![],
            verify_files_percent: None,
            max_errors: Some(1),
            parallel: Some(2),
            file_parallelism: Some(4),
            file_queue_length: Some(100),
        })
        .await
        .expect("verify parallelism flags must pass through");
}

#[tokio::test]
async fn snapshot_verify_scopes_to_sources() {
    // Issue #250: a per-policy quick verify must be scoped to the policy's
    // resolved identity via `--sources user@host:/path`, so it verifies only
    // that policy's snapshots — not every identity sharing the repository.
    let s = argv_gate_shim(
        "snapshot verify --sources app-config@app:/pvc/app-config --verify-files-percent 100",
    );
    let client = client_for(&s);
    client
        .snapshot_verify(&VerifyOptions {
            sources: vec!["app-config@app:/pvc/app-config".into()],
            verify_files_percent: Some(100),
            max_errors: None,
            parallel: None,
            file_parallelism: None,
            file_queue_length: None,
        })
        .await
        .expect("verify --sources scope must pass through");
}

#[tokio::test]
async fn snapshot_pin_unpin_expire_estimate_validate() {
    // Each gates on its own argv; run them against fresh shims.
    let pin = argv_gate_shim("snapshot pin s1 --add protected");
    client_for(&pin)
        .snapshot_pin("s1", "protected")
        .await
        .unwrap();

    let unpin = argv_gate_shim("snapshot pin s1 --remove protected");
    client_for(&unpin)
        .snapshot_unpin("s1", "protected")
        .await
        .unwrap();

    let expire = argv_gate_shim("snapshot expire --all --delete");
    client_for(&expire).snapshot_expire(true).await.unwrap();

    let estimate = argv_gate_shim("snapshot estimate /data");
    client_for(&estimate)
        .snapshot_estimate("/data")
        .await
        .unwrap();

    let validate = argv_gate_shim("repository validate-provider");
    client_for(&validate)
        .repository_validate_provider()
        .await
        .unwrap();
}

#[tokio::test]
async fn policy_set_passes_flags() {
    let s = argv_gate_shim("policy set user@host:/d --compression zstd --add-ignore *.tmp");
    let client = client_for(&s);
    client
        .policy_set(
            "user@host:/d",
            &PolicyArgs {
                compression: Some("zstd".into()),
                ignore: vec!["*.tmp".into()],
                ..Default::default()
            },
        )
        .await
        .expect("policy set flags must pass through");
}

/// A shim that appends each invocation's argv (with the client's common
/// `--no-auto-maintenance` suffix) to `calls.log` beside itself and
/// exits 0, or 7 for any invocation whose argv starts with `fail_prefix`.
/// Returns the shim and the log path.
fn recording_shim(fail_prefix: &str) -> (Shim, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let path = dir.path().join("kopia-shim.sh");
    kopiur_kopia::testutil::write_executable(
        &path,
        &format!(
            r#"#!/bin/sh
echo "$*" >> '{log}'
case "$*" in
  "{fail_prefix}"*) echo "boom" 1>&2; exit 7 ;;
esac
exit 0
"#,
            log = log.display(),
        ),
    );
    (Shim { _dir: dir, path }, log)
}

fn recorded_calls(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// #681: the replace must DELETE the stored policy strictly before the set, as
/// two invocations. The reverse order would delete what was just written.
#[tokio::test]
async fn policy_replace_deletes_then_sets() {
    let (s, log) = recording_shim("never-matches");
    client_for(&s)
        .policy_replace(
            "u@h:/pvc/d",
            &PolicyArgs {
                ignore: vec!["/thumbs".into()],
                ..Default::default()
            },
        )
        .await
        .expect("policy replace");
    assert_eq!(
        recorded_calls(&log),
        vec![
            "policy delete u@h:/pvc/d --no-auto-maintenance",
            "policy set u@h:/pvc/d --add-ignore /thumbs --no-auto-maintenance"
        ]
    );
}

/// `files.ignoreRules: []` and nothing else: the delete is the whole job, and a
/// flagless `policy set` would fail with "no changes specified".
#[tokio::test]
async fn policy_replace_with_an_empty_spec_only_deletes() {
    let (s, log) = recording_shim("never-matches");
    client_for(&s)
        .policy_replace("u@h:/pvc/d", &PolicyArgs::default())
        .await
        .expect("policy replace");
    assert_eq!(
        recorded_calls(&log),
        vec!["policy delete u@h:/pvc/d --no-auto-maintenance"]
    );
}

/// A failed delete surfaces and stops: the set is never run on top of a policy
/// whose stale rules are still stored.
#[tokio::test]
async fn policy_replace_stops_when_the_delete_fails() {
    let (s, log) = recording_shim("policy delete");
    let err = client_for(&s)
        .policy_replace(
            "u@h:/pvc/d",
            &PolicyArgs {
                ignore: vec!["/thumbs".into()],
                ..Default::default()
            },
        )
        .await
        .expect_err("a failed delete must fail the replace");
    assert!(
        err.to_string().contains("policy delete"),
        "the error names the failing step: {err}"
    );
    assert_eq!(
        recorded_calls(&log),
        vec!["policy delete u@h:/pvc/d --no-auto-maintenance"]
    );
}

#[tokio::test]
async fn policy_show_parses_json() {
    let s = shim(
        r#"#!/bin/sh
echo '{"compression":{"compressorName":"zstd"},"splitter":{"algorithm":"DYNAMIC-4M-BUZHASH"}}'
exit 0
"#,
    );
    let client = client_for(&s);
    let v = client.policy_show("user@host:/d").await.unwrap();
    assert_eq!(v["compression"]["compressorName"], "zstd");
}
