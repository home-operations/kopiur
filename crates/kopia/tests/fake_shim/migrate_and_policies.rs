//! `snapshot migrate`'s problem report (#934) and the policy inventory verbs
//! the replication retention pin rests on (#935).

use super::*;
use kopiur_kopia::{MigrateSources, SnapshotMigrateOptions};

fn migrate_opts() -> SnapshotMigrateOptions {
    SnapshotMigrateOptions {
        source_config_path: "/cfg".into(),
        sources: MigrateSources::All,
        latest_only: false,
        parallel: None,
    }
}

/// kopia exits 0 on a per-source failure and explains itself only on stderr,
/// with no severity marker. The report keeps exactly the problem lines.
#[tokio::test]
async fn migrate_reports_kopias_problem_lines_on_exit_zero() {
    let s = shim(
        r#"#!/bin/sh
{
echo 'migrating snapshot of app@error-prone:/failed at 2026-01-01 00:00:01 UTC'
echo 'already migrated app@error-prone:/failed at 2026-01-01 00:00:02 UTC'
echo 'unable to migrate source: error migrating snapshot u@h:/data'
echo 'Error when processing "f4": unable to open file: BLOB not found'
echo 'Error when processing "f4": unable to open file: BLOB not found'
printf '\r\n'
echo 'Migration finished.'
} 1>&2
exit 0
"#,
    );
    let report = s
        .session()
        .snapshot_migrate(&migrate_opts())
        .await
        .expect("exit 0");
    assert_eq!(
        report.problems.into_iter().collect::<Vec<_>>(),
        [
            r#"Error when processing "f4": unable to open file: BLOB not found"#,
            "unable to migrate source: error migrating snapshot u@h:/data",
        ],
        "each once, sorted"
    );
}

#[tokio::test]
async fn a_clean_migrate_reports_no_problems() {
    let s = shim("#!/bin/sh\necho 'Migration finished.' 1>&2\nexit 0\n");
    let report = s
        .session()
        .snapshot_migrate(&migrate_opts())
        .await
        .expect("exit 0");
    assert_eq!(report, Default::default());
}

#[tokio::test]
async fn policy_list_parses_targets_and_retention() {
    let s = shim(
        r#"#!/bin/sh
cat <<'JSON'
[
 {"id":"a","target":{"host":"","userName":"","path":""},"retention":{"keepLatest":10,"ignoreIdenticalSnapshots":false},"files":{}},
 {"id":"b","target":{"host":"h","userName":"u","path":""},"retention":{"keepLatest":2147483647},"files":{}},
 {"id":"c","target":{"host":"h","userName":"u","path":"/p"},"files":{}}
]
JSON
"#,
    );
    let list = s.session().policy_list().await.expect("policy list");
    let targets: Vec<String> = list.iter().map(|p| p.target_spec()).collect();
    assert_eq!(targets, ["(global)", "u@h", "u@h:/p"]);
    assert_eq!(list[1].retention.keep_latest, Some(2_147_483_647));
    assert_eq!(list[2].retention, Default::default());
}

#[tokio::test]
async fn policy_set_many_names_every_target_in_one_call() {
    let s = argv_gate_shim("policy set u@h x@h --keep-latest 5");
    let policy = PolicyArgs {
        keep_latest: Some(5),
        ..Default::default()
    };
    let client = s.session();
    client
        .policy_set_many(&["u@h".to_string(), "x@h".to_string()], &policy)
        .await
        .expect("both targets on one argv");
    // No target would make kopia fail, and there is nothing to do.
    argv_gate_shim("never matched")
        .session()
        .policy_set_many(std::iter::empty(), &policy)
        .await
        .expect("empty is a no-op that runs nothing");
}

/// kopia reads stdin only once the repository is open. One that hangs before
/// that must not hang the run with it.
#[tokio::test]
async fn policy_import_times_out_when_kopia_never_reads() {
    let s = shim("#!/bin/sh\nexec sleep 30\n");
    let client = KopiaClient::builder()
        .binary(s.path())
        .default_timeout(std::time::Duration::from_millis(300))
        .build();
    let client = DirectClient::assume_connected(&client);
    // More than a pipe buffer holds.
    let policies = BTreeMap::from([("u@h:/p".to_string(), "x".repeat(1 << 20).into())]);
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.policy_import(&policies),
    )
    .await
    .expect("bounded")
    .expect_err("times out");
    assert!(matches!(err, KopiaError::Timeout { .. }), "{err:?}");
}

/// Exported policies go back in unchanged, over stdin.
#[tokio::test]
async fn policy_import_feeds_the_exported_json_on_stdin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let got = dir.path().join("stdin.json");
    let s = shim_in(
        dir,
        &format!(
            r#"#!/bin/sh
case "$*" in
  "policy export"*) echo '{{"u@h:/p":{{"retention":{{"keepDaily":2}},"files":{{}}}}}}' ;;
  "policy import"*) cat > "{}" ;;
  *) exit 9 ;;
esac
"#,
            got.display()
        ),
    );
    let client = s.session();
    let exported = client.policy_export().await.expect("export");
    client.policy_import(&exported).await.expect("import");
    let fed: BTreeMap<String, serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&got).expect("stdin captured")).expect("json");
    assert_eq!(fed, exported);
    assert_eq!(fed["u@h:/p"]["retention"]["keepDaily"], 2);
}
