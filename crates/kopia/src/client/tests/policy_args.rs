//! Policy verb args: `policy set` flags, the replace plan, tristates, scope
//! splitting, create options and throttle.

use super::*;

#[test]
fn policy_set_args_builds_keep_flags() {
    // M0b: the six create-time retention `--keep-*` fields, pinned to
    // kopia's largest safely round-tripping value at the identity scope
    // (mover's `KOPIA_KEEP_MAX`). Space-separated valued flags (verified
    // against the pinned kopia 0.23.1: `--keep-latest 2147483647` is
    // accepted; unlike the `--flag=value` grammar of the tri-state knobs
    // below, these are plain `--flag N` like `--max-parallel-snapshots`).
    let policy = PolicyArgs {
        keep_latest: Some(2_147_483_647),
        keep_hourly: Some(2_147_483_647),
        keep_daily: Some(2_147_483_647),
        keep_weekly: Some(2_147_483_647),
        keep_monthly: Some(2_147_483_647),
        keep_annual: Some(2_147_483_647),
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("user@host", &policy),
        vec![
            "policy",
            "set",
            "user@host",
            "--keep-latest",
            "2147483647",
            "--keep-hourly",
            "2147483647",
            "--keep-daily",
            "2147483647",
            "--keep-weekly",
            "2147483647",
            "--keep-monthly",
            "2147483647",
            "--keep-annual",
            "2147483647",
        ]
    );
    // Unset (the common case for a path-scoped policy) emits nothing.
    assert_eq!(
        policy_set_args("--global", &PolicyArgs::default()),
        vec!["policy", "set", "--global"]
    );
}

#[test]
fn policy_set_args_emits_ignore_identical_snapshots_as_a_valued_tristate() {
    // kopia's `--ignore-identical-snapshots` takes a VALUE (`true|false|inherit`),
    // like the other policy tri-states and unlike the `--keep-*` pairs. A bare
    // `--ignore-identical-snapshots` fails with "expected argument for flag".
    //
    // `false` must be emitted EXPLICITLY, not by omission: omitting it inherits,
    // and inheriting a repository-global `true` is exactly how #351 was
    // reachable without the CRD field ever being wired.
    let off = PolicyArgs {
        ignore_identical_snapshots: Some(false),
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("user@host", &off),
        vec![
            "policy",
            "set",
            "user@host",
            "--ignore-identical-snapshots=false",
        ]
    );
    let on = PolicyArgs {
        ignore_identical_snapshots: Some(true),
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("user@host:/pvc/data", &on),
        vec![
            "policy",
            "set",
            "user@host:/pvc/data",
            "--ignore-identical-snapshots=true",
        ]
    );
    // Unset emits nothing at all (kopia inherits).
    assert_eq!(
        policy_set_args("--global", &PolicyArgs::default()),
        vec!["policy", "set", "--global"]
    );
}

#[test]
fn policy_set_args_builds_flags() {
    let policy = PolicyArgs {
        compression: Some("zstd".into()),
        splitter: Some("DYNAMIC-4M-BUZHASH".into()),
        ignore: vec!["*.tmp".into(), "cache/".into()],
        never_compress: vec!["*.gz".into()],
        extra_args: vec!["--one-file-system".into()],
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("user@host:/p", &policy),
        vec![
            "policy",
            "set",
            "user@host:/p",
            "--compression",
            "zstd",
            "--splitter",
            "DYNAMIC-4M-BUZHASH",
            "--add-ignore",
            "*.tmp",
            "--add-ignore",
            "cache/",
            "--add-never-compress",
            "*.gz",
            "--one-file-system"
        ]
    );
    // Empty policy is just the bare command.
    assert_eq!(
        policy_set_args("--global", &PolicyArgs::default()),
        vec!["policy", "set", "--global"]
    );
}

#[test]
fn policy_replace_plan_deletes_the_stored_policy_before_setting_the_spec() {
    // #681: `--add-ignore` (and every other `policy set` list flag) is a set
    // UNION into the policy kopia already stores for the target, and an omitted
    // scalar flag keeps its stored value. So `policy set` alone can only ever
    // ADD to a scope: a rule removed from the CRD lived on in kopia forever.
    // The replace plan drops the stored policy first, so the set that follows
    // writes the spec onto an empty policy.
    let policy = PolicyArgs {
        compression: Some("zstd".into()),
        ignore: vec!["/lost+found".into(), ".snapshot".into()],
        ..Default::default()
    };
    let plan = policy_replace_plan("u@h:/pvc/immich", &policy);
    assert_eq!(plan.delete, vec!["policy", "delete", "u@h:/pvc/immich"]);
    assert_eq!(
        plan.set,
        Some(policy_set_args("u@h:/pvc/immich", &policy)),
        "the set step is exactly the spec's `policy set`, nothing appended"
    );
}

#[test]
fn policy_replace_plan_never_clears_a_list_inside_the_set() {
    // The tempting one-liner fix is `--clear-ignore --add-ignore …` in one
    // `policy set`. In kopia 0.23.1 `applyPolicyStringList` RETURNS right after
    // clearing, so that call stores an EMPTY list: every ignore rule silently
    // dropped. Verified against the real binary; the real-kopia guard is
    // `policy_replace_removes_rules_dropped_from_the_spec` in
    // tests/integration_roundtrip.rs. The plan must never take that shape.
    let policy = PolicyArgs {
        ignore: vec!["/a".into()],
        never_compress: vec!["*.gz".into()],
        ..Default::default()
    };
    let set = policy_replace_plan("u@h:/p", &policy)
        .set
        .expect("a non-empty spec has a set step");
    assert!(
        !set.iter().any(|a| a.starts_with("--clear-")),
        "a --clear-* flag swallows the --add-* flags beside it: {set:?}"
    );
}

#[test]
fn policy_replace_plan_skips_the_set_when_the_spec_writes_nothing() {
    // `files.ignoreRules: []` with no other knob resolves to an empty
    // PolicyArgs. Deleting the stored policy IS the whole job then, and a bare
    // `kopia policy set <target>` would fail anyway ("no changes specified").
    let plan = policy_replace_plan("u@h:/p", &PolicyArgs::default());
    assert_eq!(plan.delete, vec!["policy", "delete", "u@h:/p"]);
    assert_eq!(plan.set, None);
}

#[test]
fn policy_set_args_writes_max_parallel_snapshots_inherit_to_reset_it() {
    // `--max-parallel-snapshots` lives at the identity scope, which Kopiur
    // writes but does not delete (it also holds the KOPIA_KEEP_MAX pin). So an
    // unset knob has to be written as an explicit `inherit` there, or a value
    // removed from the spec would stay stored: the #681 class at the identity
    // scope. Verified: kopia 0.23.1 accepts `--max-parallel-snapshots inherit`.
    let reset = PolicyArgs {
        max_parallel_snapshots: Some(PolicyInt::Inherit),
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("u@h", &reset),
        vec![
            "policy",
            "set",
            "u@h",
            "--max-parallel-snapshots",
            "inherit"
        ]
    );
    let set = PolicyArgs {
        max_parallel_snapshots: Some(PolicyInt::Set(3)),
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("u@h", &set),
        vec!["policy", "set", "u@h", "--max-parallel-snapshots", "3"]
    );
}

#[test]
fn tristate_helpers_match_each_command_grammar() {
    // `snapshot restore` flags are kingpin `--[no-]flag` booleans…
    let mut a = Vec::new();
    push_tristate(&mut a, "flag", Some(true));
    push_tristate(&mut a, "flag", Some(false));
    push_tristate(&mut a, "flag", None);
    assert_eq!(a, vec!["--flag", "--no-flag"]);
    // …while `policy set` knobs are VALUED flags (`--flag=true|false`,
    // verified against `kopia policy set --help` 0.23). The bare/`--no-`
    // forms are rejected with "expected argument for flag" — the
    // policy_knobs e2e regression.
    let mut a = Vec::new();
    push_valued_tristate(&mut a, "flag", Some(true));
    push_valued_tristate(&mut a, "flag", Some(false));
    push_valued_tristate(&mut a, "flag", None);
    assert_eq!(a, vec!["--flag=true", "--flag=false"]);
}

#[test]
fn split_policy_scopes_moves_max_parallel_snapshots_to_identity() {
    // kopia: "max parallel snapshots cannot be specified for paths, only
    // global, username@hostname or @hostname" (the policy_knobs e2e
    // regression) — that one knob must be applied at the identity scope.
    let policy = PolicyArgs {
        compression: Some("zstd".into()),
        max_parallel_snapshots: Some(PolicyInt::Set(2)),
        max_parallel_file_reads: Some(4),
        ..Default::default()
    };
    let (path, identity) = split_policy_scopes(policy);
    assert_eq!(path.compression.as_deref(), Some("zstd"));
    // file-reads IS path-legal and stays put; snapshots moves out.
    assert_eq!(path.max_parallel_file_reads, Some(4));
    assert_eq!(path.max_parallel_snapshots, None);
    let identity = identity.expect("identity-scoped policy present");
    assert_eq!(
        identity,
        PolicyArgs {
            max_parallel_snapshots: Some(PolicyInt::Set(2)),
            ..Default::default()
        }
    );

    // Without the knob there is no identity-scoped policy at all.
    let (path, identity) = split_policy_scopes(PolicyArgs {
        compression: Some("zstd".into()),
        ..Default::default()
    });
    assert_eq!(path.compression.as_deref(), Some("zstd"));
    assert!(identity.is_none());
}

#[test]
fn policy_set_args_builds_error_handling_and_upload_flags() {
    // ADR-0005 §13(b)/§13(f): backup-side error handling + upload parallelism.
    let policy = PolicyArgs {
        ignore_cache_dirs: Some(true),
        ignore_file_errors: Some(true),
        ignore_dir_errors: Some(false),
        ignore_unknown_types: Some(true),
        max_parallel_snapshots: Some(PolicyInt::Set(4)),
        max_parallel_file_reads: Some(8),
        ..Default::default()
    };
    assert_eq!(
        policy_set_args("u@h:/p", &policy),
        vec![
            "policy",
            "set",
            "u@h:/p",
            "--ignore-cache-dirs=true",
            "--ignore-file-errors=true",
            "--ignore-dir-errors=false",
            "--ignore-unknown-types=true",
            "--max-parallel-snapshots",
            "4",
            "--max-parallel-file-reads",
            "8"
        ]
    );
}

#[test]
fn create_options_args_builds_ecc_and_algos() {
    // ADR-0005 §13(a): ECC + create-time algorithms.
    let opts = CreateOptions {
        encryption: Some("AES256-GCM-HMAC-SHA256".into()),
        splitter: Some("DYNAMIC-4M-BUZHASH".into()),
        hash: Some("BLAKE2B-256".into()),
        ecc: Some("REED-SOLOMON-CRC32".into()),
        ecc_overhead_percent: Some(2),
    };
    assert_eq!(
        opts.args(),
        vec![
            "--encryption",
            "AES256-GCM-HMAC-SHA256",
            "--object-splitter",
            "DYNAMIC-4M-BUZHASH",
            "--block-hash",
            "BLAKE2B-256",
            "--ecc",
            "REED-SOLOMON-CRC32",
            "--ecc-overhead-percent",
            "2"
        ]
    );
    // Empty options ⇒ no flags.
    assert!(CreateOptions::default().args().is_empty());
}

#[test]
fn throttle_args_builds_per_second_flags_and_empties() {
    // ADR-0005 §13(e).
    let t = ThrottleArgs {
        upload_bytes_per_second: Some(10_000_000),
        download_bytes_per_second: Some(20_000_000),
        read_ops_per_second: Some(50),
        write_ops_per_second: Some(25),
    };
    assert_eq!(
        t.args(),
        vec![
            "--upload-bytes-per-second",
            "10000000",
            "--download-bytes-per-second",
            "20000000",
            "--read-requests-per-second",
            "50",
            "--write-requests-per-second",
            "25"
        ]
    );
    assert!(!t.is_empty());
    assert!(ThrottleArgs::default().is_empty());
    assert!(ThrottleArgs::default().args().is_empty());
}
