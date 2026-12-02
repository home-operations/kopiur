use kopiur_api::backend::Backend;
use kopiur_api::common::ForeignSnapshots;
use kopiur_mover::workspec::Operation;

use super::*;

use kopiur_api::common::RepositoryKind;

use crate::error::Error;
use crate::repository::bootstrap::work_spec::{BootstrapWorkSpecInputs, bootstrap_work_spec};
use crate::repository::catalog_scan::unplaced_warning_message;

// Placement decision tests (`allowed_namespace_is_used_directly`,
// `disallowed_namespace_falls_back`, `disallowed_and_no_fallback_yields_none`)
// migrated to the `catalog` module's decision-table tests over
// `catalog::decide_cluster_placement` (M4: the pre-M4 `placement_namespace` this
// module defined is now folded into that shared, identity-aware decision fn).

// #232: a ClusterRepository is cluster-scoped, so "absent = the referrer's namespace"
// has nothing to resolve to. It used to hard-error `passwordSecretRef.namespace is
// required` on every reconcile, contradicting the field's own documentation; it now
// defaults to the operator's namespace, exactly like spec.maintenance.namespace.

#[test]
fn explicit_secret_namespace_wins_over_the_operator_namespace() {
    assert_eq!(
        cluster_secret_namespace(Some("vault"), Some("kopiur-system")).unwrap(),
        "vault"
    );
}

#[test]
fn absent_secret_namespace_defaults_to_the_operator_namespace() {
    assert_eq!(
        cluster_secret_namespace(None, Some("kopiur-system")).unwrap(),
        "kopiur-system"
    );
}

#[test]
fn absent_secret_namespace_without_an_operator_namespace_is_an_actionable_error() {
    let err = cluster_secret_namespace(None, None).expect_err("must not guess a namespace");
    let msg = err.to_string();
    // Both fixes, so an off-chart install knows either lever will do.
    assert!(
        msg.contains("encryption.passwordSecretRef.namespace"),
        "{msg}"
    );
    assert!(msg.contains("KOPIUR_NAMESPACE"), "{msg}");
    assert!(matches!(err, Error::Validation(_)), "{err:?}");
}

#[test]
fn unplaced_warning_names_the_shared_repo_fix_alongside_the_original_ones() {
    let msg = unplaced_warning_message(&["ghost", "old-host"]);
    assert!(msg.contains("ghost"), "{msg}");
    assert!(msg.contains("old-host"), "{msg}");
    // Original (pre-M4) fixes are preserved.
    assert!(msg.contains("spec.catalog.fallbackNamespace"), "{msg}");
    // M4: the shared-repository posture is now named too.
    assert!(msg.contains("identityDefaults.cluster"), "{msg}");
    assert!(msg.contains("catalog.foreignSnapshots: Ignore"), "{msg}");
}

/// #380: the cluster twin of the namespaced seed work-spec test — the seed
/// payload rides the op, and only when armed.
#[test]
fn the_cluster_bootstrap_work_spec_carries_the_seed_payload_only_when_armed() {
    use kopiur_api::backend::FilesystemBackend;
    use kopiur_mover::workspec::{RepositoryConnect, SeedConnectSource, SeedOpSpec};
    let backend = Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    });
    let build = |read_only: bool, seed: Option<SeedOpSpec>| {
        let spec = bootstrap_work_spec(
            &backend,
            BootstrapWorkSpecInputs {
                kind: RepositoryKind::ClusterRepository,
                name: "shared",
                job_ns: "kopia-system",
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
        );
        match spec.operation {
            Operation::BootstrapRepository(op) => op,
            other => panic!("expected BootstrapRepository, got {other:?}"),
        }
    };
    let plain = build(false, None);
    assert!(plain.seed.is_none());
    assert!(
        serde_json::to_value(&plain)
            .expect("serialize")
            .as_object()
            .expect("object")
            .get("seed")
            .is_none(),
        "an unarmed bootstrap must not put `seed` on the wire at all"
    );

    let armed = build(
        false,
        Some(SeedOpSpec {
            from: SeedConnectSource::Backend(Box::new(RepositoryConnect::Filesystem {
                path: "/mirror".into(),
            })),
            source_description: "Filesystem".into(),
            sync: None,
            migrate: None,
            allow_empty_source: true,
            resume: false,
            replica_throttle: Default::default(),
        }),
    );
    let carried = armed.seed.expect("the seed rides the op");
    assert!(carried.allow_empty_source);
    assert!(!carried.resume);

    // Admission refuses `spec.seed` with `mode: ReadOnly`, so the two are
    // never both set — pinned here as the belt to that brace.
    let read_only = build(true, None);
    assert!(read_only.read_only);
    assert!(read_only.seed.is_none());
}

/// M6: the ClusterRepository bootstrap work spec's maintenance-owner gating,
/// mirroring the namespaced Repository's matrix (whose test carries the full
/// combinations) — here the kind-specific lease formats are the point.
#[test]
fn cluster_bootstrap_work_spec_maintenance_owner_gating() {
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
                kind: RepositoryKind::ClusterRepository,
                name: "shared",
                job_ns: "kopia-system",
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
        );
        match spec.operation {
            Operation::BootstrapRepository(op) => op,
            other => panic!("expected BootstrapRepository, got {other:?}"),
        }
    };

    // Default: the legacy ClusterRepository lease's owner, AnyStale, no aliases.
    let op = build(false, true, false, None);
    assert_eq!(
        op.maintenance_owner.as_deref(),
        Some("kopiur@kopiur-clusterrepository-shared")
    );
    assert_eq!(op.restamp_policy, RestampPolicy::AnyStale);
    assert!(op.maintenance_owner_aliases.is_empty());
    assert!(!op.read_only);

    // Cluster set: cluster-qualified owner + OwnFormatsOnly + legacy alias.
    let op = build(false, true, false, Some("east"));
    assert_eq!(
        op.maintenance_owner.as_deref(),
        Some("kopiur@kopiur.east.clusterrepository.shared")
    );
    assert_eq!(op.restamp_policy, RestampPolicy::OwnFormatsOnly);
    assert_eq!(
        op.maintenance_owner_aliases,
        vec!["kopiur@kopiur-clusterrepository-shared".to_string()]
    );

    // ReadOnly consumer: no stamp + --readonly connect (the clobber fix).
    let op = build(true, true, false, Some("east"));
    assert_eq!(op.maintenance_owner, None);
    assert!(op.read_only);

    // Disabled / foreign-covered: no stamp, normal connect.
    assert_eq!(build(false, false, false, None).maintenance_owner, None);
    assert_eq!(build(false, true, true, None).maintenance_owner, None);
}
