//! Policy args (§13): the api spec → work-spec → kopia args mapping,
//! throttle and create options, and the recipe create flags (#708).

use super::*;

// --- §13(b)/§13(f) policy-args mapping (api spec → work-spec → kopia args) ---

#[test]
fn policy_args_from_policy_maps_all_flattened_knobs() {
    use kopiur_api::snapshot_policy::{Compression, ErrorHandling, Files, Upload};
    let spec = kopiur_api::SnapshotPolicySpec {
        repository: Some(kopiur_api::common::RepositoryRef {
            kind: Default::default(),
            name: "r".into(),
            namespace: None,
        }),
        repositories: vec![],
        identity: None,
        sources: vec![],
        copy_method: Default::default(),
        volume_snapshot_class_name: None,
        staging: None,
        group_by: None,
        retention: None,
        default_deletion_policy: None,
        compression: Some(Compression {
            compressor: Some("zstd".into()),
            never_compress: vec!["*.mp4".into()],
        }),
        files: Some(Files {
            ignore_rules: vec!["*.tmp".into(), "*/cache/*".into()],
            ignore_cache_dirs: true,
            ignore_identical_snapshots: false,
        }),
        extra_args: vec!["--one-file-system".into()],
        kopia_args: None,
        error_handling: Some(ErrorHandling {
            ignore_file_errors: true,
            ignore_dir_errors: false,
            ignore_unknown_types: true,
            // M4 flag sweep: `failFast` is a `snapshot create` argv flag, not a
            // `policy set` knob — it must NOT leak into `PolicyArgsSpec` below.
            fail_fast: true,
        }),
        upload: Some(Upload {
            max_parallel_snapshots: Some(4),
            max_parallel_file_reads: Some(8),
            // Same non-leak guard as `fail_fast` above, for `limitMb`.
            limit_mb: Some(100),
            force_hash_percent: Some(100),
        }),
        verification: None,
        preflight: None,
        suspend: false,
        hooks: None,
        mover: None,
        credential_projection: None,
        deletion: None,
        adoption: None,
        readiness: None,
        trigger: None,
    };
    let p = PolicyArgsSpec::from_policy(&spec);
    assert_eq!(p.compression.as_deref(), Some("zstd"));
    assert_eq!(p.never_compress, vec!["*.mp4".to_string()]);
    assert_eq!(p.ignore, vec!["*.tmp".to_string(), "*/cache/*".to_string()]);
    assert_eq!(p.ignore_cache_dirs, Some(true));
    assert_eq!(p.ignore_file_errors, Some(true));
    // false bools don't emit a flag (leave kopia's default), so they map to None.
    assert_eq!(p.ignore_dir_errors, None);
    assert_eq!(p.ignore_unknown_types, Some(true));
    assert_eq!(p.max_parallel_snapshots, Some(4));
    assert_eq!(p.max_parallel_file_reads, Some(8));
    assert_eq!(p.extra_args, vec!["--one-file-system".to_string()]);
    assert!(!p.is_empty());
    // M4 flag sweep: `errorHandling.failFast`/`upload.limitMb` are `snapshot
    // create` argv flags (they ride `SnapshotOp`, not `policy set`), so they
    // must not appear anywhere on the wire `PolicyArgsSpec` produces —
    // `PolicyArgsSpec` structurally has no such fields, and this proves it at
    // the JSON boundary too.
    let policy_json = serde_json::to_value(&p).unwrap();
    assert!(policy_json.get("failFast").is_none());
    assert!(policy_json.get("limitMb").is_none());

    // The kopia args builder emits the expected flags (end-to-end into argv).
    let args = p.to_kopia();
    assert_eq!(args.compression.as_deref(), Some("zstd"));
    assert_eq!(args.ignore_file_errors, Some(true));
    assert_eq!(
        args.max_parallel_snapshots,
        Some(kopiur_kopia::PolicyInt::Set(4))
    );
    // No per-policy splitter (ADR-0004 §4b).
    assert_eq!(args.splitter, None);
    // M0b: the create-time retention `keep_*` pin is NOT user-configurable and
    // never rides `PolicyArgsSpec` — `to_kopia()` must never populate it, even
    // when every other knob is set (the mover applies the pin directly,
    // separately, at the identity scope).
    assert_eq!(args.keep_latest, None);
    assert_eq!(args.keep_hourly, None);
    assert_eq!(args.keep_daily, None);
    assert_eq!(args.keep_weekly, None);
    assert_eq!(args.keep_monthly, None);
    assert_eq!(args.keep_annual, None);
}

/// A `SnapshotPolicySpec` with every optional policy surface left `None`/empty
/// except the one field the test overrides — shared by the two ignoreRules
/// glue tests below (and easy to spot the ONE field each varies).
fn empty_policy_spec() -> kopiur_api::SnapshotPolicySpec {
    kopiur_api::SnapshotPolicySpec {
        repository: Some(kopiur_api::common::RepositoryRef {
            kind: Default::default(),
            name: "r".into(),
            namespace: None,
        }),
        repositories: vec![],
        identity: None,
        sources: vec![],
        copy_method: Default::default(),
        volume_snapshot_class_name: None,
        staging: None,
        group_by: None,
        retention: None,
        default_deletion_policy: None,
        compression: None,
        files: None,
        extra_args: vec![],
        kopia_args: None,
        error_handling: None,
        upload: None,
        verification: None,
        preflight: None,
        suspend: false,
        hooks: None,
        mover: None,
        credential_projection: None,
        deletion: None,
        adoption: None,
        readiness: None,
        trigger: None,
    }
}

/// #351: the field was declared, schema-generated, documented at
/// `docs/src/content/docs/reference/crds/snapshot-policy.md` — and `from_policy` never read it,
/// so the knob did nothing at all.
///
/// Only `true` is emitted. `false`/unset must leave the PATH-scoped policy
/// untouched, for two reasons: the mover pins `false` at the identity scope on
/// every run (so the guarantee holds without this), and emitting anything here
/// would make `is_empty()` permanently false and force a `kopia policy set` on
/// every otherwise-unconfigured policy.
#[test]
fn from_policy_only_raises_ignore_identical_snapshots_on_opt_in() {
    let mut spec = empty_policy_spec();

    spec.files = Some(kopiur_api::snapshot_policy::Files {
        ignore_rules: vec![],
        ignore_cache_dirs: false,
        ignore_identical_snapshots: true,
    });
    let p = PolicyArgsSpec::from_policy(&spec);
    assert_eq!(p.ignore_identical_snapshots, Some(true));
    assert!(!p.is_empty(), "an opt-in must reach kopia");
    assert_eq!(p.to_kopia().ignore_identical_snapshots, Some(true));

    // Opted out → absent, never `Some(false)`.
    spec.files = Some(kopiur_api::snapshot_policy::Files {
        ignore_rules: vec![],
        ignore_cache_dirs: false,
        ignore_identical_snapshots: false,
    });
    let p = PolicyArgsSpec::from_policy(&spec);
    assert_eq!(p.ignore_identical_snapshots, None);
    assert!(
        p.is_empty(),
        "an opted-out policy with nothing else set must still skip `policy set`"
    );

    // Absent `files:` block → likewise absent.
    spec.files = None;
    assert_eq!(
        PolicyArgsSpec::from_policy(&spec).ignore_identical_snapshots,
        None
    );
}

/// The load-bearing glue test (task PR4): the apiserver only server-side-defaults
/// NESTED fields when the parent object is present, so a `SnapshotPolicy` that
/// omits `files:` entirely NEVER gets `Files.ignoreRules`'s schema default
/// applied — the controller glue (`PolicyArgsSpec::from_policy`'s `None` arm)
/// must apply `kopiur_api::snapshot_policy::default_ignore_rules()` itself. This
/// is the seam a regression would silently skip: `files: None` must still reach
/// the mover with the 5-entry OS-artifact exclude set.
#[test]
fn policy_args_from_absent_files_block_gets_default_ignore_rules() {
    let spec = empty_policy_spec();
    assert!(spec.files.is_none());
    let p = PolicyArgsSpec::from_policy(&spec);
    assert_eq!(
        p.ignore,
        kopiur_api::snapshot_policy::default_ignore_rules()
    );
    // ignore_cache_dirs is untouched by the ignoreRules default — still None
    // (absent `files:` leaves kopia's own default for that knob).
    assert_eq!(p.ignore_cache_dirs, None);
    assert!(
        !p.is_empty(),
        "a non-empty `ignore` means the mover DOES run `kopia policy set`"
    );
}

/// The explicit opt-out (`files: { ignoreRules: [] }`) must NOT be overridden by
/// the glue's default — only the wholly-absent `files: None` case falls back to
/// `default_ignore_rules()`. A present-but-empty `Files` is honored verbatim.
#[test]
fn policy_args_from_explicit_opt_out_files_is_empty() {
    use kopiur_api::snapshot_policy::Files;
    let mut spec = empty_policy_spec();
    spec.files = Some(Files {
        ignore_rules: vec![],
        ignore_cache_dirs: false,
        ignore_identical_snapshots: false,
    });
    let p = PolicyArgsSpec::from_policy(&spec);
    assert!(
        p.ignore.is_empty(),
        "explicit ignoreRules: [] must opt fully out, got {:?}",
        p.ignore
    );
    assert!(p.is_empty());
}

// --- §13(e) throttle mapping ---

#[test]
fn throttle_from_mover_defaults_maps_and_empties() {
    use kopiur_api::common::{MoverDefaults, Throttle};
    let defaults = MoverDefaults {
        throttle: Some(Throttle {
            upload_bytes_per_second: Some(5_000_000),
            download_bytes_per_second: None,
            read_ops_per_second: Some(20),
            write_ops_per_second: None,
        }),
        ..Default::default()
    };
    let t = ThrottleSpec::from_mover_defaults(Some(&defaults));
    assert_eq!(t.upload_bytes_per_second, Some(5_000_000));
    assert_eq!(t.read_ops_per_second, Some(20));
    assert!(!t.is_empty());
    let args = t.to_kopia().args();
    assert!(
        args.windows(2)
            .any(|w| w == ["--upload-bytes-per-second", "5000000"])
    );

    // No throttle ⇒ empty (mover skips the call).
    assert!(ThrottleSpec::from_mover_defaults(None).is_empty());
    assert!(ThrottleSpec::from_mover_defaults(Some(&MoverDefaults::default())).is_empty());
}

// --- §13(a) create-options (ECC) mapping ---

#[test]
fn create_options_from_create_maps_ecc_and_algos() {
    use kopiur_api::common::{CreateBehavior, Ecc};
    let create = CreateBehavior {
        enabled: true,
        encryption: Some("AES256-GCM-HMAC-SHA256".into()),
        splitter: Some("DYNAMIC-4M-BUZHASH".into()),
        hash: Some("BLAKE2B-256".into()),
        ecc: Some(Ecc {
            algorithm: Some("REED-SOLOMON-CRC32".into()),
            overhead_percent: Some(2),
        }),
    };
    let c = CreateOptionsSpec::from_create(Some(&create));
    assert_eq!(c.encryption.as_deref(), Some("AES256-GCM-HMAC-SHA256"));
    assert_eq!(c.ecc.as_deref(), Some("REED-SOLOMON-CRC32"));
    assert_eq!(c.ecc_overhead_percent, Some(2));
    assert!(!c.is_empty());
    // Args reach kopia's `repository create` flags.
    let args = c.to_kopia().args();
    assert!(
        args.windows(2)
            .any(|w| w == ["--ecc", "REED-SOLOMON-CRC32"])
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["--ecc-overhead-percent", "2"])
    );

    // Absent ⇒ empty.
    assert!(CreateOptionsSpec::from_create(None).is_empty());
}

/// #708: the recipe's `snapshot create` flags resolve from the policy — absent
/// fields stay absent (no flag, today's behaviour), set ones carry through.
#[test]
fn recipe_create_flags_carry_force_hash_and_kopia_args() {
    let none = RecipeCreateFlags::from_policy(&empty_policy_spec());
    assert_eq!(none, RecipeCreateFlags::default());

    let mut spec = empty_policy_spec();
    spec.upload = Some(kopiur_api::snapshot_policy::Upload {
        force_hash_percent: Some(100),
        ..Default::default()
    });
    spec.kopia_args = Some(kopiur_api::snapshot_policy::KopiaArgs {
        snapshot_create: vec!["--log-level=debug".into()],
        policy_set: vec!["--max-file-size=10".into()],
    });
    let flags = RecipeCreateFlags::from_policy(&spec);
    assert_eq!(flags.force_hash_percent, Some(100));
    assert_eq!(flags.extra_args, vec!["--log-level=debug".to_string()]);
    // `policySet` rides the policy, never `snapshot create`.
    let policy = PolicyArgsSpec::from_policy(&spec);
    assert_eq!(policy.extra_args, vec!["--max-file-size=10".to_string()]);
}

/// #708: the legacy `spec.extraArgs` keeps reaching `policy set` unchanged.
#[test]
fn legacy_extra_args_still_reach_policy_set() {
    let mut spec = empty_policy_spec();
    spec.extra_args = vec!["--one-file-system=true".into()];
    assert_eq!(
        PolicyArgsSpec::from_policy(&spec).extra_args,
        vec!["--one-file-system=true".to_string()]
    );
}
