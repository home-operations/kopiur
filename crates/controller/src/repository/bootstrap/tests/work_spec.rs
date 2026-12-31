//! The kind-aware bootstrap work-spec builder, namespaced `Repository` cases
//! (the `ClusterRepository` lease formats are pinned in
//! `cluster_repository::tests`; byte-identity per kind in
//! `repository::tests::golden`).

use kopiur_api::backend::Backend;
use kopiur_api::common::{ForeignSnapshots, RepositoryKind};
use kopiur_mover::workspec::Operation;

use crate::repository::bootstrap::work_spec::{BootstrapWorkSpecInputs, bootstrap_work_spec};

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
            BootstrapWorkSpecInputs {
                kind: RepositoryKind::Repository,
                name: "nas",
                job_ns: "billing",
                auto_create: true,
                create_block: None,
                pinned_unique_id: None,
                create_via_reinit_ack: false,
                probe_only,
                create: None,
                throttle: Default::default(),
                cluster: None,
                foreign: ForeignSnapshots::Fallback,
                read_only: false,
                maintenance_enabled: true,
                foreign_maintenance: false,
                parameters: None,
                ca_bundle_pem: None,
                seed: None,
            },
        )
        .unwrap();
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
            BootstrapWorkSpecInputs {
                kind: RepositoryKind::Repository,
                name: "nas",
                job_ns: "billing",
                auto_create: true,
                create_block: None,
                pinned_unique_id: None,
                create_via_reinit_ack: false,
                probe_only: false,
                create: None,
                throttle: Default::default(),
                cluster: None,
                foreign: ForeignSnapshots::Fallback,
                read_only,
                maintenance_enabled: true,
                foreign_maintenance: false,
                parameters: None,
                ca_bundle_pem: None,
                seed,
            },
        )
        .unwrap();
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
            BootstrapWorkSpecInputs {
                kind: RepositoryKind::Repository,
                name: "nas",
                job_ns: "billing",
                auto_create: true,
                create_block: None,
                pinned_unique_id: None,
                create_via_reinit_ack: false,
                probe_only: false,
                create: None,
                throttle: Default::default(),
                cluster,
                foreign,
                read_only: false,
                maintenance_enabled: true,
                foreign_maintenance: false,
                parameters: None,
                ca_bundle_pem: None,
                seed: None,
            },
        )
        .unwrap();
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
            BootstrapWorkSpecInputs {
                kind: RepositoryKind::Repository,
                name: "nas",
                job_ns: "billing",
                auto_create: true,
                create_block: None,
                pinned_unique_id: None,
                create_via_reinit_ack: false,
                probe_only: false,
                create: None,
                throttle: Default::default(),
                cluster,
                foreign: ForeignSnapshots::Fallback,
                read_only,
                maintenance_enabled: enabled,
                foreign_maintenance: foreign_m,
                parameters: None,
                ca_bundle_pem: None,
                seed: None,
            },
        )
        .unwrap();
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
