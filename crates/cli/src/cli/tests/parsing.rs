use super::*;

#[test]
fn suspend_parses_every_kind_including_aliases() {
    for (token, kind) in [
        ("policy", SuspendableKindArg::Policy),
        ("schedule", SuspendableKindArg::Schedule),
        ("repository", SuspendableKindArg::Repository),
        ("cluster-repository", SuspendableKindArg::ClusterRepository),
        ("clusterrepo", SuspendableKindArg::ClusterRepository),
        ("replication", SuspendableKindArg::Replication),
        (
            "snapshot-replication",
            SuspendableKindArg::SnapshotReplication,
        ),
        (
            "snapshotreplication",
            SuspendableKindArg::SnapshotReplication,
        ),
    ] {
        let cli = parse(&["suspend", token, "x"]).unwrap();
        match cli.command {
            Command::Suspend(a) => {
                assert_eq!(a.kind, kind, "token {token}");
                assert_eq!(a.name, "x");
            }
            other => panic!("expected suspend, got {other:?}"),
        }
    }
}

#[test]
fn clap_kinds_convert_to_the_ops_kinds_they_name() {
    // A swapped arm here would suspend (or replicate) the wrong kind while
    // still parsing and printing the one the user asked for, so pin every
    // mapping rather than trusting the variant names to line up.
    use kopiur_ops::replication::ReplicationKind;
    use kopiur_ops::suspend::SuspendableKind;
    for (arg, kind) in [
        (SuspendableKindArg::Policy, SuspendableKind::Policy),
        (SuspendableKindArg::Schedule, SuspendableKind::Schedule),
        (SuspendableKindArg::Repository, SuspendableKind::Repository),
        (
            SuspendableKindArg::ClusterRepository,
            SuspendableKind::ClusterRepository,
        ),
        (
            SuspendableKindArg::Replication,
            SuspendableKind::Replication,
        ),
        (
            SuspendableKindArg::SnapshotReplication,
            SuspendableKind::SnapshotReplication,
        ),
    ] {
        assert_eq!(SuspendableKind::from(arg), kind, "{arg:?}");
    }
    assert_eq!(
        ReplicationKind::from(ReplicationKindArg::Repository),
        ReplicationKind::RepositoryReplication
    );
    assert_eq!(
        ReplicationKind::from(ReplicationKindArg::Snapshot),
        ReplicationKind::SnapshotReplication
    );
}

#[test]
fn namespace_conflicts_with_all_namespaces() {
    let err = parse(&["snapshots", "list", "-n", "x", "-A"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn repository_kind_requires_repository() {
    let err = parse(&[
        "snapshots",
        "list",
        "--repository-kind",
        "cluster-repository",
    ])
    .unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
}

#[test]
fn snapshots_list_accepts_all_filters_and_globals_anywhere() {
    let cli = parse(&[
        "snapshots",
        "list",
        "--policy",
        "nightly",
        "--origin",
        "discovered",
        "--repository",
        "nas",
        "--repository-kind",
        "clusterrepo",
        "-o",
        "wide",
        "-A",
    ])
    .unwrap();
    assert!(cli.global.all_namespaces);
    assert_eq!(cli.global.output, crate::output::OutputFormat::Wide);
    let Command::Snapshots(SnapshotsCommand::List(args)) = cli.command else {
        panic!("expected snapshots list");
    };
    assert_eq!(args.policy.as_deref(), Some("nightly"));
    assert_eq!(args.origin, Some(OriginFilter::Discovered));
    assert_eq!(args.repository.as_deref(), Some("nas"));
    assert_eq!(args.repository_kind, RepositoryKindArg::ClusterRepository);
}

#[test]
fn ls_parses_snapshot_path_and_transport_flags() {
    let cli = parse(&[
        "ls",
        "nightly-1",
        "sub/dir",
        "--session-ttl",
        "30m",
        "-o",
        "wide",
    ])
    .unwrap();
    let Command::Ls(args) = cli.command else {
        panic!("expected ls");
    };
    assert_eq!(args.common.snapshot, "nightly-1");
    assert_eq!(args.path.as_deref(), Some("sub/dir"));
    assert_eq!(
        args.common.ttl(),
        std::time::Duration::from_secs(30 * 60),
        "--session-ttl parses go-style durations"
    );
    assert!(!args.common.local);
}

#[test]
fn session_ttl_defaults_to_fifteen_minutes() {
    let cli = parse(&["ls", "nightly-1"]).unwrap();
    let Command::Ls(args) = cli.command else {
        panic!("expected ls");
    };
    // Must equal the mover BrowseSessionOp wire default (900s).
    assert_eq!(args.common.ttl().as_secs(), 900);
    assert_eq!(
        args.common.ttl().as_secs(),
        kopiur_mover::workspec::BrowseSessionOp::default().ttl_seconds
    );
}

#[test]
fn kopia_bin_requires_local() {
    let err = parse(&["cat", "s", "a.txt", "--kopia-bin", "/usr/bin/kopia"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    let ok = parse(&[
        "cat",
        "s",
        "a.txt",
        "--local",
        "--kopia-bin",
        "/usr/bin/kopia",
    ])
    .unwrap();
    let Command::Cat(args) = ok.command else {
        panic!("expected cat");
    };
    assert!(args.common.local);
    assert_eq!(
        args.common.kopia_bin.as_deref(),
        Some(std::path::Path::new("/usr/bin/kopia"))
    );
}

#[test]
fn download_takes_optional_dest_and_browse_takes_keep() {
    let cli = parse(&["download", "s", "sub/b.txt", "/tmp/b.txt"]).unwrap();
    let Command::Download(args) = cli.command else {
        panic!("expected download");
    };
    assert_eq!(args.path, "sub/b.txt");
    assert_eq!(
        args.dest.as_deref(),
        Some(std::path::Path::new("/tmp/b.txt"))
    );

    let cli = parse(&["browse", "s", "--keep"]).unwrap();
    let Command::Browse(args) = cli.command else {
        panic!("expected browse");
    };
    assert!(args.keep);
}

#[test]
fn session_end_requires_exactly_one_of_snapshot_or_repository() {
    // Neither → required-group error.
    let err = parse(&["session", "end"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    // Both → conflict.
    let err = parse(&["session", "end", "snap", "--repository", "nas"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    // Repository + kind alias works.
    let cli = parse(&[
        "session",
        "end",
        "--repository",
        "nas",
        "--repository-kind",
        "clusterrepo",
    ])
    .unwrap();
    let Command::Session(SessionCommand::End(args)) = cli.command else {
        panic!("expected session end");
    };
    assert_eq!(args.repository.as_deref(), Some("nas"));
    assert_eq!(args.repository_kind, RepositoryKindArg::ClusterRepository);
}

#[test]
fn origin_filter_values_match_operator_label_values() {
    // These must equal the values the controller stamps on the origin label
    // (serde camelCase encoding of kopiur_api::Origin).
    for (filter, origin) in [
        (OriginFilter::Scheduled, kopiur_api::Origin::Scheduled),
        (OriginFilter::Manual, kopiur_api::Origin::Manual),
        (OriginFilter::Discovered, kopiur_api::Origin::Discovered),
        (OriginFilter::Adopted, kopiur_api::Origin::Adopted),
        (OriginFilter::Replicated, kopiur_api::Origin::Replicated),
    ] {
        let wire = serde_json::to_value(origin).unwrap();
        assert_eq!(wire, filter.label_value());
    }
}

#[test]
fn origin_filter_covers_every_origin_variant() {
    // NOT compiler-forced: OriginFilter is a hand-mirrored clap enum, so a
    // new `Origin` variant added without a filter variant would silently
    // make `--origin` unable to select it (the pre-existing missing
    // `Adopted` was exactly this failure). Pin the counts together, and
    // require the mapping to reach every Origin variant.
    use clap::ValueEnum;
    let filters = OriginFilter::value_variants();
    assert_eq!(
        filters.len(),
        kopiur_api::Origin::ALL.len(),
        "OriginFilter must have one variant per kopiur_api::Origin variant"
    );
    for origin in kopiur_api::Origin::ALL {
        assert!(
            filters
                .iter()
                .any(|f| kopiur_api::Origin::from(*f) == *origin),
            "no OriginFilter maps to {origin:?}"
        );
    }
}
