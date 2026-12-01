use super::*;

// --- flags → shared-layer requests ------------------------------------
//
// The conversions are where a flag goes missing silently: the builders in
// `kopiur-ops` can only serialize what they were handed. These tests are
// the "no flag dropped" guard at that seam.

/// Parse a `restore` command line and take the args out of the tree.
fn restore_args(flags: &[&str]) -> RestoreArgs {
    let cli = parse(&[&["restore"], flags].concat())
        .unwrap_or_else(|e| panic!("flags {flags:?} should parse: {e}"));
    match cli.command {
        Command::Restore(a) => *a,
        other => panic!("expected restore, got {other:?}"),
    }
}

/// The conversion for every source × target combination clap accepts (3×3):
/// each pair must select the matching externally-tagged variant, and the
/// source's own flags must ride along.
#[test]
fn restore_args_convert_for_every_source_target_combination() {
    let sources: [(&[&str], &str); 3] = [
        (
            &["--from-snapshot", "snap1", "--snapshot-namespace", "src"],
            "SnapshotRef",
        ),
        (
            &[
                "--from-policy",
                "pol1",
                "--policy-namespace",
                "src",
                "--offset",
                "2",
            ],
            "FromPolicy",
        ),
        (
            &[
                "--identity",
                "pg@media:/pvc/data",
                "--repository",
                "repo1",
                "--as-of",
                "2026-06-01T00:00:00Z",
                "--offset",
                "3",
            ],
            "Identity",
        ),
    ];
    let targets: [(&[&str], &str); 3] = [
        (&["--to-pvc", "existing"], "PvcRef"),
        (&["--create-pvc", "fresh", "--size", "1Gi"], "Pvc"),
        (&["--populator"], "Populator"),
    ];
    for (source_flags, source_kind) in sources {
        for (target_flags, target_kind) in targets {
            let flags: Vec<&str> = source_flags.iter().chain(target_flags).copied().collect();
            let args = restore_args(&flags);
            let req = RestoreRequest::try_from(&args).expect("valid target flags");
            assert_eq!(req.source.kind_str(), source_kind, "{flags:?}");
            assert_eq!(req.target.kind_str(), target_kind, "{flags:?}");
            // The source's and target's own flags survive the conversion.
            assert_source_flags_landed(&req.source);
            assert_target_flags_landed(&req.target);
        }
    }
}

/// Every source flag `restore_args_convert_for_every_source_target_combination`
/// passes must reach the request, and every flag it does NOT pass must stay
/// absent — a field silently replaced by `None` in the conversion has to
/// fail here. Lifted out of the 3×3 loop so its asserts sit at nesting
/// level 0 (the cognitive-complexity ratchet counts each one).
fn assert_source_flags_landed(source: &RestoreSource) {
    match source {
        RestoreSource::SnapshotRef(r) => {
            assert_eq!(r.name, "snap1");
            assert_eq!(r.namespace.as_deref(), Some("src"));
        }
        RestoreSource::FromPolicy(p) => {
            assert_eq!(p.name, "pol1");
            assert_eq!(p.namespace.as_deref(), Some("src"));
            assert_eq!(p.offset, 2);
            assert!(p.source_path.is_none());
            assert!(p.as_of.is_none());
        }
        RestoreSource::Identity(i) => {
            assert_eq!(i.username, "pg");
            assert_eq!(i.hostname, "media");
            assert_eq!(i.source_path.as_deref(), Some("/pvc/data"));
            // The point-in-time selectors are identity's too, and are
            // `Option<i64>`/`Option<String>` here rather than fromPolicy's
            // defaulted `offset: i64`.
            assert_eq!(i.as_of.as_deref(), Some("2026-06-01T00:00:00Z"));
            assert_eq!(i.offset, Some(3));
            // `--snapshot-id` conflicts with --as-of/--offset at parse
            // time, so it gets its own case below; unset means absent.
            assert!(i.snapshot_id.is_none());
        }
    }
}

/// The target half of [`assert_source_flags_landed`].
fn assert_target_flags_landed(target: &RestoreTarget) {
    match target {
        RestoreTarget::PvcRef(r) => assert_eq!(r.name, "existing"),
        RestoreTarget::Pvc(t) => {
            assert_eq!(t.name, "fresh");
            assert_eq!(t.capacity.as_deref(), Some("1Gi"));
        }
        RestoreTarget::Populator(_) => {}
        // No flag builds it (see `cli_builds_every_restore_target_it_supports`),
        // so a conversion that produced one is itself the bug.
        RestoreTarget::StreamExec(t) => panic!("the CLI never builds streamExec: {t:?}"),
    }
}

/// `--snapshot-id` pins an exact kopia snapshot on an identity source. It
/// cannot ride the 3×3 case above — clap makes it conflict with
/// `--as-of`/`--offset` — so it is guarded here, on the same seam: dropping
/// `snapshot_id` from the conversion must fail a test.
#[test]
fn identity_snapshot_id_reaches_the_request() {
    let args = restore_args(&[
        "--identity",
        "pg@media:/pvc/data",
        "--repository",
        "nas",
        "--snapshot-id",
        "abc123",
        "--to-pvc",
        "data",
    ]);
    let req = RestoreRequest::try_from(&args).expect("valid target flags");
    let RestoreSource::Identity(identity) = &req.source else {
        panic!("expected identity, got {:?}", req.source);
    };
    assert_eq!(identity.snapshot_id.as_deref(), Some("abc123"));
    // The selectors it excludes stay absent.
    assert!(identity.as_of.is_none());
    assert!(identity.offset.is_none());
}

/// `--path` (repeatable) is the partial-restore selection (#689): every
/// occurrence reaches `spec.selection.paths` in order, and no `--path`
/// leaves `selection` absent (a whole-root restore).
#[test]
fn path_flags_reach_the_selection() {
    let args = restore_args(&[
        "--from-snapshot",
        "snap1",
        "--to-pvc",
        "mp3",
        "--path",
        "docs/report.odt",
        "--path",
        "music/album",
    ]);
    let req = RestoreRequest::try_from(&args).expect("valid flags");
    assert_eq!(
        req.selection,
        Some(PathSelection {
            paths: vec!["docs/report.odt".into(), "music/album".into()],
        })
    );

    let whole = restore_args(&["--from-snapshot", "snap1", "--to-pvc", "mp3"]);
    assert_eq!(RestoreRequest::try_from(&whole).unwrap().selection, None);
}

#[test]
fn cli_builds_every_restore_target_it_supports() {
    // THE compile-time obligation. `RestoreTarget` is matched exhaustively
    // here, so a fifth variant cannot land without deciding whether the CLI
    // grows a flag for it or is documented as manifest-only. Without this,
    // a new target silently becomes unreachable from `kubectl kopiur restore`
    // and nothing says so.
    let flags_for = |t: &RestoreTarget| -> Option<Vec<&'static str>> {
        match t {
            RestoreTarget::PvcRef(_) => Some(vec!["--to-pvc", "existing"]),
            RestoreTarget::Pvc(_) => Some(vec!["--create-pvc", "fresh", "--size", "1Gi"]),
            RestoreTarget::Populator(_) => Some(vec!["--populator"]),
            // Manifest-only: piping a virtual file into a command in a running
            // Pod needs a selector, a container and an argv, which is a YAML
            // shape rather than a flag set. The refusal message names it.
            RestoreTarget::StreamExec(_) => None,
        }
    };

    // Each supported target's flags really do build that target.
    for (target, expected) in [
        (
            RestoreTarget::PvcRef(ObjectRef {
                name: "existing".into(),
                namespace: None,
            }),
            "PvcRef",
        ),
        (
            RestoreTarget::Pvc(PvcTemplate {
                name: "fresh".into(),
                storage_class_name: None,
                capacity: Some("1Gi".into()),
                access_modes: vec![],
            }),
            "Pvc",
        ),
        (RestoreTarget::Populator(PopulatorTarget {}), "Populator"),
    ] {
        let flags = flags_for(&target).expect("a supported target has flags");
        let mut all = vec!["--from-snapshot", "snap1"];
        all.extend_from_slice(&flags);
        let built = restore_target_from_args(&restore_args(&all)).expect("supported target");
        assert_eq!(built.kind_str(), expected, "{flags:?}");
        assert_eq!(built.kind_str(), target.kind_str());
    }
}

#[test]
fn an_unresolvable_target_names_the_flags_and_the_manifest_only_one() {
    // clap should make this unreachable; if its group wiring ever regresses,
    // the CLI must print a sentence rather than panic with a backtrace.
    let mut args = restore_args(&["--from-snapshot", "snap1", "--populator"]);
    args.populator = false; // simulate the group letting "no target" through
    let err = RestoreRequest::try_from(&args).expect_err("no target is a refusal");
    let msg = err.to_string();
    assert!(msg.contains("(none)"), "names what was seen: {msg}");
    assert!(msg.contains("--to-pvc") && msg.contains("--create-pvc"));
    // The one target the CLI genuinely cannot build is named, so a user after
    // it is sent to the manifest instead of concluding it does not exist.
    assert!(msg.contains("streamExec"), "{msg}");
    assert!(
        msg.contains("https://kopiur.home-operations.com/stream-sources/"),
        "{msg}"
    );

    // More than one target is the same refusal, and lists both.
    let mut two = restore_args(&["--from-snapshot", "snap1", "--to-pvc", "existing"]);
    two.populator = true;
    let msg = restore_target_from_args(&two)
        .expect_err("two targets")
        .to_string();
    assert!(
        msg.contains("--to-pvc, --populator"),
        "lists every flag seen: {msg}"
    );
}

/// A `restore` invocation with EVERY flag set, for the two "no flag
/// dropped" sweeps below. They are split so the option sweep's 13 asserts
/// don't compound the other's cognitive complexity.
fn all_flags_restore_args() -> RestoreArgs {
    restore_args(&[
        "--from-policy",
        "pol1",
        "--policy-namespace",
        "other",
        "--as-of",
        "2026-06-01T00:00:00Z",
        "--offset",
        "2",
        "--source-path",
        "/pvc/postgres-data",
        "--create-pvc",
        "fresh",
        "--size",
        "10Gi",
        "--storage-class",
        "fast",
        "--access-mode",
        "ReadWriteOnce",
        "--access-mode",
        "ReadOnlyMany",
        "--enable-file-deletion",
        "--ignore-permission-errors",
        "false",
        "--write-files-atomically",
        "true",
        "--parallel",
        "4",
        "--write-sparse-files",
        "true",
        "--skip-owners",
        "true",
        "--skip-permissions",
        "false",
        "--skip-times",
        "true",
        "--overwrite-files",
        "false",
        "--overwrite-directories",
        "false",
        "--overwrite-symlinks",
        "true",
        "--ignore-errors",
        "false",
        "--skip-existing",
        "true",
        "--credential-projection",
        "--on-missing-snapshot",
        "continue",
        "--wait-timeout",
        "5m",
        "--backoff-limit",
        "1",
        "--active-deadline-seconds",
        "600",
        "--pod-startup-deadline-seconds",
        "300",
        "--repository",
        "nas",
        "--repository-kind",
        "cluster-repository",
        "--repository-namespace",
        "infra",
        "--name",
        "my-restore",
    ])
}

/// The restore-options-dropped bug class, at the conversion: EVERY flag
/// must land on the request.
#[test]
fn restore_args_conversion_drops_no_flag() {
    let req = RestoreRequest::try_from(&all_flags_restore_args()).expect("valid target flags");

    let RestoreSource::FromPolicy(source) = &req.source else {
        panic!("expected fromPolicy, got {:?}", req.source);
    };
    assert_eq!(source.name, "pol1");
    assert_eq!(source.namespace.as_deref(), Some("other"));
    assert_eq!(source.as_of.as_deref(), Some("2026-06-01T00:00:00Z"));
    assert_eq!(source.offset, 2);
    assert_eq!(source.source_path.as_deref(), Some("/pvc/postgres-data"));

    let RestoreTarget::Pvc(target) = &req.target else {
        panic!("expected created pvc, got {:?}", req.target);
    };
    assert_eq!(target.name, "fresh");
    assert_eq!(target.capacity.as_deref(), Some("10Gi"));
    assert_eq!(target.storage_class_name.as_deref(), Some("fast"));
    assert_eq!(
        target.access_modes,
        vec![
            kopiur_api::common::PvcAccessMode::ReadWriteOnce,
            kopiur_api::common::PvcAccessMode::ReadOnlyMany
        ]
    );

    let repository = req.repository.as_ref().expect("--repository set");
    assert_eq!(
        repository.kind,
        kopiur_api::common::RepositoryKind::ClusterRepository
    );
    assert_eq!(repository.name, "nas");
    assert_eq!(repository.namespace.as_deref(), Some("infra"));

    let policy = req.policy.as_ref().expect("policy set");
    assert_eq!(
        policy.on_missing_snapshot,
        Some(kopiur_api::OnMissingSnapshot::Continue)
    );
    assert_eq!(policy.wait_timeout.as_deref(), Some("5m"));

    let failure = req.failure_policy.as_ref().expect("failure policy set");
    assert_eq!(failure.backoff_limit, Some(1));
    assert_eq!(failure.active_deadline_seconds, Some(600));
    assert_eq!(failure.pod_startup_deadline_seconds, Some(300));

    assert!(req.credential_projection);
    assert_eq!(req.name.as_deref(), Some("my-restore"));
}

/// The same sweep for the 13 kopia restore-option flags, split into its own
/// test so its assert count doesn't compound the one above's.
#[test]
fn restore_args_conversion_drops_no_option_flag() {
    let req = RestoreRequest::try_from(&all_flags_restore_args()).expect("valid target flags");
    let options = req.options.as_ref().expect("options set");
    assert!(options.enable_file_deletion);
    assert_eq!(options.ignore_permission_errors, Some(false));
    assert_eq!(options.write_files_atomically, Some(true));
    assert_eq!(options.parallel, Some(4));
    assert_eq!(options.write_sparse_files, Some(true));
    assert_eq!(options.skip_owners, Some(true));
    assert_eq!(options.skip_permissions, Some(false));
    assert_eq!(options.skip_times, Some(true));
    assert_eq!(options.overwrite_files, Some(false));
    assert_eq!(options.overwrite_directories, Some(false));
    assert_eq!(options.overwrite_symlinks, Some(true));
    assert_eq!(options.ignore_errors, Some(false));
    assert_eq!(options.skip_existing, Some(true));
}

/// A bare restore carries no optional noise into the request — an
/// unset-flags default must stay `None`, not an empty sub-object.
#[test]
fn a_bare_restore_converts_to_an_empty_request() {
    let args = restore_args(&["--from-snapshot", "snap1", "--to-pvc", "data"]);
    let req = RestoreRequest::try_from(&args).expect("valid target flags");
    assert!(req.repository.is_none());
    assert!(req.options.is_none());
    assert!(req.policy.is_none());
    assert!(req.failure_policy.is_none());
    assert!(!req.credential_projection);
    assert!(req.name.is_none());
}

/// The same guard for `snapshot now`: every flag must reach the request,
/// and the CLI-only ones (`--wait`/`--logs`/`--timeout`) must not.
#[test]
fn snapshot_now_args_conversion_drops_no_flag() {
    let cli = parse(&[
        "snapshot",
        "now",
        "--policy",
        "nightly",
        "--name",
        "pre-upgrade",
        "--tag",
        "reason=pre-upgrade",
        "--tag",
        "ticket=123",
        "--deletion-policy",
        "retain",
        "--pin",
        "--description",
        "before the upgrade",
        "--backoff-limit",
        "0",
        "--active-deadline-seconds",
        "120",
        "--pod-startup-deadline-seconds",
        "60",
        "--repository",
        "nas",
        "--wait",
        "--logs",
    ])
    .expect("should parse");
    let Command::Snapshot(SnapshotCommand::Now(args)) = cli.command else {
        panic!("expected snapshot now");
    };
    let req = SnapshotNowRequest::from(&args);
    assert_eq!(req.policy, "nightly");
    assert_eq!(req.name.as_deref(), Some("pre-upgrade"));
    assert_eq!(
        req.tags,
        vec![
            ("reason".to_string(), "pre-upgrade".to_string()),
            ("ticket".to_string(), "123".to_string()),
        ]
    );
    assert_eq!(
        req.deletion_policy,
        Some(kopiur_api::DeletionPolicy::Retain)
    );
    assert!(req.pin);
    assert_eq!(req.description.as_deref(), Some("before the upgrade"));
    let failure = req.failure_policy.as_ref().expect("failure policy set");
    assert_eq!(failure.backoff_limit, Some(0));
    assert_eq!(failure.active_deadline_seconds, Some(120));
    assert_eq!(failure.pod_startup_deadline_seconds, Some(60));
    assert_eq!(req.repository.as_deref(), Some("nas"));

    // A bare invocation carries nothing optional.
    let cli = parse(&["snapshot", "now", "--policy", "nightly"]).expect("should parse");
    let Command::Snapshot(SnapshotCommand::Now(args)) = cli.command else {
        panic!("expected snapshot now");
    };
    let bare = SnapshotNowRequest::from(&args);
    assert!(bare.name.is_none());
    assert!(bare.tags.is_empty());
    assert!(bare.deletion_policy.is_none());
    assert!(!bare.pin);
    assert!(bare.description.is_none());
    assert!(bare.failure_policy.is_none());
    assert!(bare.repository.is_none());
}
