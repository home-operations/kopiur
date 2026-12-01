use super::*;
use chrono::Utc;
use kopiur_kopia::{SnapshotSource, SnapshotStats};

/// The stale-terminal-Job recycle gate: a spec edit must re-bootstrap even
/// a terminally-`Failed` repository at once (not after the failed Job's
/// TTL), while a Job stamped with the LIVE generation — the replacement
/// launch itself — must always be consumed, success or failure, so a
/// persistently-broken spec still parks `Failed` instead of livelocking.
#[test]
fn stale_bootstrap_job_recycles_only_older_generations() {
    // Old-generation terminal Job + edited spec ⇒ stale, recycle.
    assert!(stale_bootstrap_job(Some("2"), Some(3), None, None));
    // The replacement Job (stamped with the live generation) is never
    // stale — its failure result must reach finalize and park `Failed`.
    assert!(!stale_bootstrap_job(Some("3"), Some(3), None, None));
    // Pre-annotation Job (operator upgrade window): provenance unreadable,
    // fall through to the existing consume path.
    assert!(!stale_bootstrap_job(None, Some(3), None, None));
    // No live generation (never set by the apiserver in practice): inert.
    assert!(!stale_bootstrap_job(Some("2"), None, None, None));
    // Garbage stamp: controller-written annotation was rewritten; a fresh
    // bootstrap is the safe read.
    assert!(stale_bootstrap_job(
        Some("not-a-number"),
        Some(3),
        None,
        None
    ));
}

/// #435: an `allow-reinitialize` ack bumps no generation, so the ack stamp
/// is the only thing that can recycle a terminal "reinitialize blocked" Job
/// promptly instead of at the kube TTL.
#[test]
fn stale_bootstrap_job_recycles_on_a_newly_applied_reinitialize_ack() {
    // The Job that reported the block was launched with no ack; the user has
    // now applied one ⇒ stale, recycle and relaunch as a real create.
    assert!(stale_bootstrap_job(Some("3"), Some(3), None, Some("U1")));
    // The Job launched WITH that ack is the ack'd run itself — never stale,
    // or the run would be recycled before its result could be consumed.
    assert!(!stale_bootstrap_job(
        Some("3"),
        Some(3),
        Some("U1"),
        Some("U1")
    ));
    // A second, different ack (the pin rotated and the user acked again)
    // recycles the Job launched for the previous one.
    assert!(stale_bootstrap_job(
        Some("3"),
        Some(3),
        Some("U1"),
        Some("U2")
    ));

    // THE `is_some()` GUARD. Right after a successful ack'd re-initialize the
    // pin is U2, so the still-applied `U1` annotation is no longer valid and
    // `live_ack` is `None` — while the GOOD Job is still stamped `U1`. A bare
    // `live != stamped` would recycle that Job and throw away the catalog
    // listing nothing has consumed yet.
    assert!(!stale_bootstrap_job(Some("3"), Some(3), Some("U1"), None));
    // ...and the generation half still decides when there is no live ack.
    assert!(stale_bootstrap_job(Some("2"), Some(3), Some("U1"), None));
}

/// #435: only an `Allowed { via_reinit_ack: true }` gate yields a stampable
/// ack — everything else, including an ordinary first bootstrap, must stamp
/// nothing so ordinary Jobs stay byte-identical to pre-#435.
#[test]
fn valid_reinit_ack_is_only_the_acked_gate() {
    use health::CreateGate::*;
    assert_eq!(
        valid_reinit_ack(
            Allowed {
                via_reinit_ack: true
            },
            Some("U1")
        ),
        Some("U1")
    );
    assert_eq!(
        valid_reinit_ack(
            Allowed {
                via_reinit_ack: false
            },
            Some("U1")
        ),
        None
    );
    assert_eq!(valid_reinit_ack(PinnedOnceReady, Some("U1")), None);
    assert_eq!(
        valid_reinit_ack(DisabledBySpec { also_pinned: true }, Some("U1")),
        None
    );

    let stamped = bootstrap_reinit_ack_annotation(Some("U1"));
    assert_eq!(
        stamped.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION),
        Some(&"U1".to_string())
    );
    assert!(bootstrap_reinit_ack_annotation(None).is_empty());
}

/// #414: `probe_only` rides the bootstrap op verbatim, so a probe-style
/// launch with no catalog work due skips the O(snapshots) listing in the
/// mover — and any other launch keeps the full run.
#[test]
fn the_bootstrap_work_spec_threads_probe_only() {
    use kopiur_api::backend::FilesystemBackend;
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let build = |probe_only: bool| {
        let spec = bootstrap_work_spec(
            &backend,
            "nas",
            "billing",
            true,
            None,
            None,
            false,
            true,
            probe_only,
            None,
            Default::default(),
            None,
            ForeignSnapshots::Fallback,
            false,
            true,
            false,
            None,
            None,
            None,
        );
        match spec.operation {
            Operation::BootstrapRepository(op) => op,
            other => panic!("expected BootstrapRepository, got {other:?}"),
        }
    };
    assert!(build(true).probe_only);
    assert!(!build(false).probe_only);
}

/// #380: the seed payload rides the bootstrap op, and only when armed.
#[test]
fn the_bootstrap_work_spec_carries_the_seed_payload_only_when_one_is_armed() {
    use kopiur_api::backend::FilesystemBackend;
    use kopiur_mover::workspec::{SeedConnectSource, SeedModeSpec, SeedOpSpec};
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let build = |read_only: bool, seed: Option<SeedOpSpec>| {
        let spec = bootstrap_work_spec(
            &backend,
            "nas",
            "billing",
            true,
            None,
            None,
            false,
            true,
            false,
            None,
            Default::default(),
            None,
            ForeignSnapshots::Fallback,
            read_only,
            true,
            false,
            None,
            None,
            seed,
        );
        match spec.operation {
            Operation::BootstrapRepository(op) => op,
            other => panic!("expected BootstrapRepository, got {other:?}"),
        }
    };
    // No seed armed: the wire shape is byte-identical to pre-#380 — the key
    // is absent entirely, so an older mover parses what we write.
    let plain = build(false, None);
    assert!(plain.seed.is_none());
    let json = serde_json::to_value(&plain).expect("serialize");
    assert!(
        json.as_object().expect("object").get("seed").is_none(),
        "an unarmed bootstrap must not put `seed` on the wire at all"
    );

    // Armed: the payload rides verbatim, resume included.
    let op = SeedOpSpec {
        from: SeedConnectSource::Backend(Box::new(
            kopiur_mover::workspec::RepositoryConnect::Filesystem {
                path: "/mirror".into(),
            },
        )),
        source_description: "Filesystem".into(),
        sync: None,
        migrate: None,
        allow_empty_source: false,
        resume: true,
        replica_throttle: Default::default(),
    };
    let armed = build(false, Some(op.clone()));
    let carried = armed.seed.expect("the seed rides the op");
    assert_eq!(carried.mode(), SeedModeSpec::Blob);
    assert!(carried.resume);
    assert_eq!(carried.source_description, "Filesystem");

    // A ReadOnly repository never carries one. Admission refuses
    // `spec.seed` with `mode: ReadOnly` outright (a read-only repository
    // refuses every write, so the seed could never complete), and the
    // caller's `seed_armed` is the only source of this value — so the two
    // are never both set. Pinned here as the belt to that brace.
    let read_only = build(true, None);
    assert!(read_only.read_only);
    assert!(read_only.seed.is_none());
}

/// #380: a `spec.seed` edit while a seeding Job is in flight. The running
/// Job is NOT killed — it finishes, and its result is discarded as stale by
/// the existing generation machinery, so the next pass launches a fresh
/// seed for the live spec. The seed-attempt marker survives, so that fresh
/// launch RESUMES rather than reporting the AlreadyInitialized no-op over
/// whatever the interrupted attempt left at the backend.
#[test]
fn editing_spec_seed_mid_flight_discards_the_in_flight_result_as_stale() {
    // The Job was stamped with the pre-edit generation; the edit bumped it.
    assert!(stale_bootstrap_job(Some("4"), Some(5), None, None));
    // Its replacement (stamped with the live generation) is consumed
    // normally — success or failure — so a persistently-broken seed spec
    // still surfaces instead of livelocking.
    assert!(!stale_bootstrap_job(Some("5"), Some(5), None, None));
    // And the marker is what makes the relaunch a RESUME.
    let marker = kopiur_api::seed::SeedStatus {
        started_at: Some("2026-08-17T00:00:00Z".into()),
        ..Default::default()
    };
    assert!(kopiur_api::seed::seed_resume(true, Some(&marker)));
}

#[test]
fn bootstrap_generation_annotation_stamps_the_launch_generation() {
    let a = bootstrap_generation_annotation(Some(7));
    assert_eq!(
        a.get(crate::consts::BOOTSTRAP_GENERATION_ANNOTATION)
            .map(String::as_str),
        Some("7")
    );
    assert!(bootstrap_generation_annotation(None).is_empty());
}

/// #798: the launch stamps the password Secret revision on the Job, and a
/// finished Job gives exactly that revision back — nothing when the launch
/// had none, or when the Job predates the stamp.
#[test]
fn the_credential_version_round_trips_through_the_bootstrap_job() {
    let stamped = bootstrap_credential_annotation(Some("8841"));
    assert_eq!(
        stamped
            .get(crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION)
            .map(String::as_str),
        Some("8841")
    );
    assert_eq!(
        io::bootstrap_job_credential_version(Some(&stamped)),
        Some("8841")
    );

    assert!(bootstrap_credential_annotation(None).is_empty());
    assert!(bootstrap_credential_annotation(Some("")).is_empty());

    // A Job launched before the stamp existed carries only the others.
    let old_job = bootstrap_generation_annotation(Some(7));
    assert_eq!(io::bootstrap_job_credential_version(Some(&old_job)), None);
    assert_eq!(io::bootstrap_job_credential_version(None), None);
    let empty = BTreeMap::from([(
        crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION.to_string(),
        String::new(),
    )]);
    assert_eq!(io::bootstrap_job_credential_version(Some(&empty)), None);
}

fn entry(id: &str) -> SnapshotListEntry {
    SnapshotListEntry {
        id: id.into(),
        source: SnapshotSource {
            host: "h".into(),
            user_name: "u".into(),
            path: "/p".into(),
        },
        description: String::new(),
        start_time: Utc::now(),
        end_time: Utc::now(),
        stats: SnapshotStats::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

fn entry_sized(id: &str, path: &str, end: chrono::DateTime<Utc>, size: u64) -> SnapshotListEntry {
    let mut e = entry(id);
    e.source.path = path.into();
    e.end_time = end;
    e.stats.total_size = size;
    e
}

#[test]
fn logical_bytes_sums_newest_snapshot_per_source() {
    let t0 = Utc::now();
    let t1 = t0 + chrono::Duration::seconds(10);
    let listing = vec![
        // Source /a: older 100, newer 150 → counts 150 (not 250).
        entry_sized("a-old", "/a", t0, 100),
        entry_sized("a-new", "/a", t1, 150),
        // Source /b: single snapshot 40.
        entry_sized("b", "/b", t0, 40),
    ];
    assert_eq!(logical_bytes_under_management(&listing), 190);
    assert_eq!(logical_bytes_under_management(&[]), 0);
}

#[test]
fn catalog_window_override_only_ever_shrinks_the_window() {
    let ann = |v: &str| {
        std::collections::BTreeMap::from([(
            crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION.to_string(),
            v.to_string(),
        )])
    };
    assert_eq!(catalog_window_override(&ann("2")), Some(2));
    assert_eq!(catalog_window_override(&ann(" 7 ")), Some(7));
    let max = kopiur_mover::bootstrap::MAX_RETURNED_SNAPSHOTS.to_string();
    assert_eq!(catalog_window_override(&ann(&max)), Some(1000));
    for bad in ["0", "1001", "99999999", "-3", "two", ""] {
        assert_eq!(catalog_window_override(&ann(bad)), None, "{bad:?}");
    }
    assert_eq!(catalog_window_override(&Default::default()), None);
}

#[test]
fn bootstrap_work_spec_arms_the_prefilter_only_under_cluster_mode_and_ignore() {
    // M5: mirrors `cluster_repository`'s identical rule — the mover's
    // foreign-suffix prefilter is armed only when there IS a cluster identity
    // AND the effective policy is `Ignore` (never under `Fallback`, which needs
    // the entries back so the scan can count them).
    use kopiur_api::backend::FilesystemBackend;
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let prefilter = |cluster: Option<&str>, foreign: ForeignSnapshots| {
        let spec = bootstrap_work_spec(
            &backend,
            "nas",
            "billing",
            true,
            None,
            None,
            false,
            true,
            false,
            None,
            Default::default(),
            cluster,
            foreign,
            false,
            true,
            false,
            None,
            None,
            None,
        );
        match spec.operation {
            Operation::BootstrapRepository(op) => op.catalog_foreign_prefilter_cluster,
            other => panic!("expected BootstrapRepository, got {other:?}"),
        }
    };

    // No cluster identity: never armed, regardless of the foreign policy.
    assert_eq!(prefilter(None, ForeignSnapshots::Ignore), None);
    assert_eq!(prefilter(None, ForeignSnapshots::Fallback), None);
    // Cluster identity + Fallback: must not prefilter.
    assert_eq!(prefilter(Some("east"), ForeignSnapshots::Fallback), None);
    // Cluster identity + Ignore: armed with the cluster suffix.
    assert_eq!(
        prefilter(Some("east"), ForeignSnapshots::Ignore),
        Some("east".to_string())
    );
    // Empty-string cluster behaves like unset (matches classify_hostname's rule).
    assert_eq!(prefilter(Some(""), ForeignSnapshots::Ignore), None);
}

/// M6: the bootstrap work spec's maintenance-owner gating matrix. Column
/// legend: (read_only, maintenance_enabled, foreign_maintenance, cluster).
#[test]
fn bootstrap_work_spec_maintenance_owner_gating_matrix() {
    use kopiur_api::backend::FilesystemBackend;
    use kopiur_mover::workspec::RestampPolicy;
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let build = |read_only: bool, enabled: bool, foreign_m: bool, cluster: Option<&str>| {
        let spec = bootstrap_work_spec(
            &backend,
            "nas",
            "billing",
            true,
            None,
            None,
            false,
            true,
            false,
            None,
            Default::default(),
            cluster,
            ForeignSnapshots::Fallback,
            read_only,
            enabled,
            foreign_m,
            None,
            None,
            None,
        );
        match spec.operation {
            Operation::BootstrapRepository(op) => op,
            other => panic!("expected BootstrapRepository, got {other:?}"),
        }
    };

    // Default (writable, enabled, no foreign, no cluster): stamp exactly
    // as before M6 — AnyStale, the legacy lease's owner, no aliases,
    // read-write connect.
    let op = build(false, true, false, None);
    assert_eq!(
        op.maintenance_owner.as_deref(),
        Some("kopiur@kopiur-billing-nas")
    );
    assert_eq!(op.restamp_policy, RestampPolicy::AnyStale);
    assert!(op.maintenance_owner_aliases.is_empty());
    assert!(!op.read_only);

    // Cluster set: cluster-qualified owner, OwnFormatsOnly, legacy alias.
    let op = build(false, true, false, Some("east"));
    assert_eq!(
        op.maintenance_owner.as_deref(),
        Some("kopiur@kopiur.east.billing.nas")
    );
    assert_eq!(op.restamp_policy, RestampPolicy::OwnFormatsOnly);
    assert_eq!(
        op.maintenance_owner_aliases,
        vec!["kopiur@kopiur-billing-nas".to_string()]
    );
    assert!(!op.read_only);

    // ReadOnly: NO owner stamp at all (the consumer-clobbers-owner fix)
    // AND a --readonly connect, with or without cluster.
    for cluster in [None, Some("east")] {
        let op = build(true, true, false, cluster);
        assert_eq!(op.maintenance_owner, None, "cluster={cluster:?}");
        assert!(op.read_only, "cluster={cluster:?}");
        assert!(
            op.maintenance_owner_aliases.is_empty(),
            "cluster={cluster:?}"
        );
    }

    // Maintenance disabled: no stamp, but still a read-write connect
    // (the repo itself is writable; only owner-stamping is opted out).
    let op = build(false, false, false, Some("east"));
    assert_eq!(op.maintenance_owner, None);
    assert!(!op.read_only);

    // Foreign (externally-authored) Maintenance covers the repo: its
    // ownership.owner has no relation to ours — never stamp.
    let op = build(false, true, true, None);
    assert_eq!(op.maintenance_owner, None);
    assert!(!op.read_only);
}
