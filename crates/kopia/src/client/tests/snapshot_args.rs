//! Snapshot verb args: `snapshot create` (incl. #708 force-hash and extra
//! args), `snapshot list --all`, and `snapshot migrate`.

use super::*;

#[test]
fn snapshot_create_args_default_is_todays_argv() {
    // M4 flag sweep (issue #216 category sweep): all-default `opts` must
    // reproduce the pre-M4 argv byte-for-byte — no dormant knob sneaks a flag
    // in when nothing was set.
    let mut tags = BTreeMap::new();
    tags.insert("app".to_string(), "db".to_string());
    assert_eq!(
        snapshot_create_args(
            "/data",
            None,
            &tags,
            None,
            &SnapshotCreateOptions::default()
        ),
        vec!["snapshot", "create", "/data", "--json", "--tags", "app:db"]
    );
    assert_eq!(
        snapshot_create_args(
            "/data",
            None,
            &BTreeMap::new(),
            Some("u@h:/data"),
            &SnapshotCreateOptions::default()
        ),
        vec![
            "snapshot",
            "create",
            "/data",
            "--json",
            "--override-source",
            "u@h:/data"
        ]
    );
}

#[test]
fn snapshot_create_args_fail_fast_upload_limit_and_description() {
    // Smoke-tested against pinned kopia 0.23.1: `snapshot create --fail-fast
    // --upload-limit-mb 100 --description "smoke test"` is accepted.
    let opts = SnapshotCreateOptions {
        fail_fast: Some(true),
        upload_limit_mb: Some(100),
        description: Some("smoke test".to_string()),
        ..Default::default()
    };
    assert_eq!(
        snapshot_create_args("/data", None, &BTreeMap::new(), None, &opts),
        vec![
            "snapshot",
            "create",
            "/data",
            "--json",
            "--fail-fast",
            "--upload-limit-mb",
            "100",
            "--description",
            "smoke test"
        ]
    );
    // `fail_fast: Some(false)` emits the negated kingpin form, same grammar as
    // `snapshot restore`'s tri-states (push_tristate), not `policy set`'s
    // valued tri-states.
    let opts_false = SnapshotCreateOptions {
        fail_fast: Some(false),
        ..Default::default()
    };
    assert_eq!(
        snapshot_create_args("/data", None, &BTreeMap::new(), None, &opts_false),
        vec!["snapshot", "create", "/data", "--json", "--no-fail-fast"]
    );
}

/// #708: `forceHashPercent` reaches `snapshot create` as `--force-hash <n>`;
/// absent emits nothing (kopia's default, 0). Verified against the pinned kopia
/// 0.23.1 by `integration_roundtrip.rs`'s in-place-rewrite test.
#[test]
fn snapshot_create_args_force_hash_is_emitted_only_when_set() {
    let base = snapshot_create_args(
        "/data",
        None,
        &BTreeMap::new(),
        None,
        &SnapshotCreateOptions::default(),
    );
    assert!(!base.iter().any(|a| a.starts_with("--force-hash")));
    for pct in [0u8, 37, 100] {
        let opts = SnapshotCreateOptions {
            force_hash_percent: Some(pct),
            ..Default::default()
        };
        let args = snapshot_create_args("/data", None, &BTreeMap::new(), None, &opts);
        assert_eq!(
            &args[4..],
            &["--force-hash".to_string(), pct.to_string()],
            "{args:?}"
        );
    }
}

/// #708: `kopiaArgs.snapshotCreate` is appended verbatim AFTER every flag Kopiur
/// sets, so kopia sees Kopiur's own flags first and the extras last.
#[test]
fn snapshot_create_args_appends_extra_args_last() {
    let opts = SnapshotCreateOptions {
        fail_fast: Some(true),
        extra_args: vec!["--log-level=debug".into(), "--send-snapshot-report".into()],
        ..Default::default()
    };
    let args = snapshot_create_args("/data", None, &BTreeMap::new(), None, &opts);
    assert_eq!(
        args,
        vec![
            "snapshot",
            "create",
            "/data",
            "--json",
            "--fail-fast",
            "--log-level=debug",
            "--send-snapshot-report"
        ]
    );
}

#[test]
fn snapshot_list_all_args_passes_all() {
    // `--all` with NO `<source>` positional. On kopia 0.23.1 a source-less
    // `snapshot list` already returns every identity, so the flag is redundant
    // there in practice — but its help text ("not just current username/host")
    // reads as though it were load-bearing, and the callers that use this
    // (replication enumeration, post-migrate verification, the `spec.seed`
    // empty-repository backstop) all make decisions that strand or accept a
    // repository. Passing it unconditionally is what keeps those decisions off
    // a kopia default that could change without the flag name changing with it.
    // Both halves of that behavior are pinned against the real binary by the
    // `sync_to_seeds_*` integration test.
    assert_eq!(
        snapshot_list_all_args(),
        vec!["snapshot", "list", "--json", "--all"]
    );
}

#[test]
fn snapshot_migrate_args_all_sources_and_no_policies_default() {
    // The kopiur-default shape: --all + the MANDATORY EXPLICIT --no-policies
    // (kopia's own --policies default is TRUE; omission would import the
    // source repository's kopia policies).
    let opts = SnapshotMigrateOptions {
        source_config_path: "/cfg/src.config".into(),
        sources: MigrateSources::All,
        latest_only: false,
        parallel: None,
        policies: MigratePolicies::None,
    };
    assert_eq!(
        snapshot_migrate_args(&opts),
        vec![
            "snapshot",
            "migrate",
            "--source-config",
            "/cfg/src.config",
            "--all",
            "--no-policies"
        ]
    );
    // MigratePolicies defaults to None — the operator owns policy.
    assert_eq!(MigratePolicies::default(), MigratePolicies::None);
}

#[test]
fn snapshot_migrate_args_sources_list_latest_only_and_parallel() {
    // One --sources per list entry, in order; --latest-only and --parallel
    // between the sources and the policy mode.
    let opts = SnapshotMigrateOptions {
        source_config_path: "/cfg/src.config".into(),
        sources: MigrateSources::List(vec!["alice@hosta:/data".into(), "bob@hostb:/other".into()]),
        latest_only: true,
        parallel: Some(4),
        policies: MigratePolicies::None,
    };
    assert_eq!(
        snapshot_migrate_args(&opts),
        vec![
            "snapshot",
            "migrate",
            "--source-config",
            "/cfg/src.config",
            "--sources",
            "alice@hosta:/data",
            "--sources",
            "bob@hostb:/other",
            "--latest-only",
            "--parallel",
            "4",
            "--no-policies"
        ]
    );
}

#[test]
fn snapshot_migrate_args_policy_modes() {
    // Every MigratePolicies variant renders explicitly — None is NEVER an
    // omission (kopia defaults --policies true), Copy is the bare flag, and
    // CopyOverwrite adds --overwrite-policies after it.
    let base = |policies| SnapshotMigrateOptions {
        source_config_path: "/cfg/src.config".into(),
        sources: MigrateSources::All,
        latest_only: false,
        parallel: None,
        policies,
    };
    let tail_for = |policies| {
        let args = snapshot_migrate_args(&base(policies));
        args[5..].to_vec()
    };
    assert_eq!(tail_for(MigratePolicies::None), vec!["--no-policies"]);
    assert_eq!(tail_for(MigratePolicies::Copy), vec!["--policies"]);
    assert_eq!(
        tail_for(MigratePolicies::CopyOverwrite),
        vec!["--policies", "--overwrite-policies"]
    );
}
