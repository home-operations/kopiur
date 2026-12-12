use super::*;

// --- pvcConsumer is backup-source-only: rejected on Restore AND Maintenance ---

#[test]
fn pvc_consumer_is_forbidden_on_non_backup_kinds() {
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PvcConsumerInherit};

    // The shared guard powers both validate_restore and validate_maintenance.
    let with_consumer = MoverSpec {
        inherit_security_context_from: Some(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit::default(),
        )),
        ..Default::default()
    };
    let err = forbid_pvc_consumer(&with_consumer, "maintenance", "Use X.").unwrap_err();
    match err {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(
                field,
                "maintenance.mover.inheritSecurityContextFrom.pvcConsumer"
            );
            assert!(reason.contains("backup source"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }

    // workloadSelector and explicit contexts are fine on non-backup kinds.
    let selector_ok = MoverSpec {
        inherit_security_context_from: Some(InheritSecurityContextFrom::WorkloadSelector(
            crate::common::PodSelector {
                pod_selector: Default::default(),
                container: None,
            },
        )),
        ..Default::default()
    };
    assert!(forbid_pvc_consumer(&selector_ok, "restore", "x").is_ok());
    assert!(forbid_pvc_consumer(&MoverSpec::default(), "maintenance", "x").is_ok());
}

#[test]
fn forbid_snapshot_inherit_rejects_only_the_snapshot_variant() {
    use crate::common::{
        InheritSecurityContextFrom, MoverSpec, PodSelector, PvcConsumerInherit, SnapshotInherit,
    };

    let err = forbid_snapshot_inherit(
        &mover_with_inherit(InheritSecurityContextFrom::Snapshot(SnapshotInherit {})),
        "snapshotPolicy",
        "restore-only; use pvcConsumer/workloadSelector.",
    )
    .unwrap_err();
    match err {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert_eq!(
                field,
                "snapshotPolicy.mover.inheritSecurityContextFrom.snapshot"
            );
            assert!(reason.contains("restore-only"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }

    // Every other shape passes through untouched.
    for ok in [
        mover_with_inherit(InheritSecurityContextFrom::WorkloadSelector(PodSelector {
            pod_selector: Default::default(),
            container: None,
        })),
        mover_with_inherit(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit::default(),
        )),
        MoverSpec::default(),
    ] {
        assert!(forbid_snapshot_inherit(&ok, "maintenance", "x").is_ok());
    }
}

#[test]
fn snapshot_inherit_is_forbidden_on_snapshot_policy() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    use crate::snapshot_policy::SnapshotPolicySpec;

    let mut spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n",
    );
    assert!(validate_backup_config(&spec).is_empty(), "baseline valid");
    spec.mover = Some(mover_with_inherit(InheritSecurityContextFrom::Snapshot(
        SnapshotInherit {},
    )));
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .find(|e| {
            matches!(e, ValidationError::InvalidFieldValue { field, .. }
                if field == "snapshotPolicy.mover.inheritSecurityContextFrom.snapshot")
        })
        .map(|e| e.to_string())
        .unwrap_or_else(|| panic!("expected the snapshot-inherit rejection, got: {errs:?}"));
    // What/why/fix: a backup reads the LIVE workload; `snapshot` is restore-only.
    assert!(msg.contains("workloadSelector"), "{msg}");
    assert!(msg.contains("restore-only"), "{msg}");
}

#[test]
fn snapshot_inherit_is_forbidden_on_maintenance() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};
    use crate::maintenance::{MaintenanceSpec, Ownership};

    let mut spec = MaintenanceSpec {
        repository: repo_ref(RepositoryKind::Repository, None),
        schedule: crate::maintenance::default_maintenance_schedule(),
        ownership: Ownership {
            owner: "kopiur/prod/nas".into(),
            owner_aliases: Vec::new(),
            takeover_policy: Default::default(),
        },
        mover: None,
        failure_policy: None,
        credential_projection: None,
        readiness: None,
    };
    assert!(validate_maintenance(&spec).is_empty(), "baseline valid");
    spec.mover = Some(mover_with_inherit(InheritSecurityContextFrom::Snapshot(
        SnapshotInherit {},
    )));
    let errs = validate_maintenance(&spec);
    let named = errs.iter().any(|e| {
        matches!(e, ValidationError::InvalidFieldValue { field, .. }
            if field == "maintenance.mover.inheritSecurityContextFrom.snapshot")
    });
    assert!(
        named,
        "expected the snapshot-inherit rejection, got: {errs:?}"
    );
}

#[test]
fn snapshot_inherit_on_replication_is_covered_by_the_whole_field_rejection() {
    use crate::common::{InheritSecurityContextFrom, SnapshotInherit};

    // RepositoryReplication rejects `inheritSecurityContextFrom` ENTIRELY
    // (`forbid_inherit`), so the new variant is rejected without a per-variant rule
    // — verified here so the coverage cannot silently regress if that ever changes.
    let err = super::forbid_inherit(
        &mover_with_inherit(InheritSecurityContextFrom::Snapshot(SnapshotInherit {})),
        "RepositoryReplication spec",
        "is not honored by a replication mover",
    )
    .expect_err("the snapshot variant must be caught by the whole-field rejection");
    assert!(
        err.to_string().contains("inheritSecurityContextFrom"),
        "{err}"
    );
}

#[test]
fn snapshot_inherit_is_valid_on_restore_with_every_source() {
    use crate::restore::RestoreSpec;

    // All admission-time source shapes accept the variant: `snapshotRef` reads the
    // CR directly; `fromPolicy`/`identity` (with or without a pinned snapshotID)
    // resolve recorded meta via the controller's CR-catalog search.
    let sources = [
        "source: { snapshotRef: { name: b } }\nrepository: { kind: Repository, name: r }\n",
        "source: { fromPolicy: { name: pg } }\nrepository: { kind: Repository, name: r }\n",
        "source: { identity: { username: u, hostname: h } }\n\
         repository: { kind: Repository, name: r }\n",
        "source: { identity: { username: u, hostname: h, snapshotID: k1 } }\n\
         repository: { kind: Repository, name: r }\n",
    ];
    for src in sources {
        let yaml = format!(
            "{src}target: {{ pvcRef: {{ name: restored }} }}\n\
             mover: {{ inheritSecurityContextFrom: {{ snapshot: {{}} }} }}\n"
        );
        let spec: RestoreSpec = crate::testutil::from_yaml(&yaml);
        assert!(
            validate_restore(&spec).is_ok(),
            "snapshot inherit must be valid with source: {src}"
        );
        assert!(validate_restore_spec(&spec).is_empty(), "{src}");
    }
}

#[test]
fn snapshot_inherit_is_allowed_with_populator_but_live_pod_variants_are_not() {
    use crate::restore::RestoreSpec;

    // `snapshot` needs no live pod at provision time — the recorded identity is
    // resolved in the controller before the Job — so it is the ONE inherit mode
    // valid with `target.populator` (deliberate carve-out).
    let ok: RestoreSpec = crate::testutil::from_yaml(
        "source: { fromPolicy: { name: pg } }\n\
         target: { populator: {} }\n\
         mover: { inheritSecurityContextFrom: { snapshot: {} } }\n",
    );
    assert!(validate_restore(&ok).is_ok());

    // The live-pod variant keeps its populator rejection.
    let selector: RestoreSpec = crate::testutil::from_yaml(
        "source: { fromPolicy: { name: pg } }\n\
         target: { populator: {} }\n\
         mover: { inheritSecurityContextFrom: { workloadSelector: { podSelector: { \
         matchLabels: { app: pg } } } } }\n",
    );
    let err = validate_restore(&selector).unwrap_err();
    assert!(
        matches!(&err, ValidationError::InvalidFieldValue { field, .. }
            if field == "restore.mover.inheritSecurityContextFrom"),
        "got {err:?}"
    );
}

// --- validate_mover: inheritSecurityContextFrom COMBINES with explicit (container / pod) ---

/// `inheritSecurityContextFrom` alongside an explicit `securityContext`/`podSecurityContext`
/// used to be rejected as mutually exclusive. They are adjacent merge layers
/// (`inherited ⊂ explicit`), so the pair is now accepted: the explicit context overrides the
/// inherited one field-wise, fills what the workload does not pin, and stands in alone when
/// inheritance cannot resolve a pod.
///
/// The old rationale — "so the privileged-mover gate runs on exactly one source" — was never
/// true: the gate has always evaluated the merged hardened+moverDefaults+recipe product, which
/// `enforce_security_context_invariants` normalizes first.
#[test]
fn mover_inherit_combines_with_explicit_contexts() {
    use crate::common::ObjectRef;
    use crate::common::{InheritSecurityContextFrom, MoverSpec, PodSelector};
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;

    let inherit = || {
        Some(InheritSecurityContextFrom::WorkloadSelector(PodSelector {
            pod_selector: LabelSelector::default(),
            container: None,
        }))
    };

    // inherit + container securityContext → accepted (explicit overrides the inherited UID).
    let with_container = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        inherit_security_context_from: inherit(),
        ..Default::default()
    };
    assert!(validate_mover(&with_container, "Restore mover").is_ok());

    // inherit + POD securityContext → accepted (e.g. force an fsGroup, inherit the rest).
    let with_pod = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
        inherit_security_context_from: inherit(),
        ..Default::default()
    };
    assert!(validate_mover(&with_pod, "Restore mover").is_ok());

    // …and through the Restore validator, which is where users actually hit it.
    let mut spec = restore_with(
        RestoreSource::SnapshotRef(ObjectRef {
            name: "b".into(),
            namespace: None,
        }),
        None,
    );
    spec.mover = Some(with_container);
    assert!(validate_restore(&spec).is_ok());

    // inherit alone, and explicit container+pod together, remain fine.
    let inherit_only = MoverSpec {
        inherit_security_context_from: inherit(),
        ..Default::default()
    };
    assert!(validate_mover(&inherit_only, "Restore mover").is_ok());
    let explicit_both = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(validate_mover(&explicit_both, "Restore mover").is_ok());
}

/// The `merged` snippet in `deploy/examples/18-inherit-security-context.yaml` — inherit +
/// explicit override — must deserialize into the real typed spec AND pass validation. Guards
/// the example the docs page teaches from rotting (and from the field names being wrong:
/// these types do not `deny_unknown_fields`, so a typo'd optional key is silently dropped).
#[test]
fn example_18_merged_policy_is_valid() {
    let file = include_str!("../../../../../deploy/examples/18-inherit-security-context.yaml");
    // Pick the document by name — the file's last document is a commented-out Restore, so
    // "take the last chunk" would silently test nothing.
    let doc = file
        .split("\n---\n")
        .find(|d| d.contains("name: app-data-merged"))
        .expect("the `merged` policy document must exist in example 18");
    // YAML -> serde_json::Value -> typed, the way the cluster does it (CLAUDE.md §5):
    let policy: crate::snapshot_policy::SnapshotPolicy = crate::testutil::from_yaml(doc);

    let mover = policy.spec.mover.as_ref().expect("mover set");
    assert!(
        mover.inherit_security_context_from.is_some(),
        "inheritSecurityContextFrom must survive deserialization (not a dropped unknown key)"
    );
    assert_eq!(
        mover.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000),
        "the explicit override must survive deserialization"
    );
    assert_eq!(
        mover
            .pod_security_context
            .as_ref()
            .and_then(|p| p.supplemental_groups.clone()),
        Some(vec![3001]),
    );
    // And the pair the docs teach must actually be accepted.
    validate_mover(mover, "SnapshotPolicy mover").expect("inherit + explicit must be accepted");
}
