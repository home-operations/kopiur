//! The `Operation` envelope: the externally-tagged shape, defaults, the
//! browse session, `TargetRef.claimKey` (#443), and one repository access
//! answer per operation.

use super::*;

#[test]
fn browse_session_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::BrowseSession(BrowseSessionOp { ttl_seconds: 1800 }),
        identity: sample_identity(),
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: sample_target(),
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "BrowseSession");
    // Externally tagged on the wire: { "browseSession": { "ttlSeconds": 1800 } }.
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["operation"]["browseSession"]["ttlSeconds"], 1800);
}

#[test]
fn browse_session_ttl_defaults_to_15_minutes() {
    // An omitted ttlSeconds deserializes to the 900s default — the wire
    // contract a CLI that sends `{"browseSession": {}}` relies on.
    let op: BrowseSessionOp = serde_json::from_str("{}").unwrap();
    assert_eq!(op.ttl_seconds, 900);
    assert_eq!(BrowseSessionOp::default().ttl_seconds, 900);
}

#[test]
fn externally_tagged_operation_shape() {
    // Assert the wire shape is externally tagged: { "snapshot": {...} }.
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Snapshot(SnapshotOp {
            stdin: None,
            source_path: "/data".into(),
            tags: BTreeMap::new(),
            policy: Default::default(),
            fail_fast: None,
            upload_limit_mb: None,
            description: None,
            force_hash_percent: None,
            create_extra_args: vec![],
        }),
        identity: sample_identity(),
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: sample_target(),
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    assert!(v["operation"]["snapshot"].is_object());
    assert!(v["operation"]["snapshot"]["sourcePath"].is_string());
    // Repository is externally tagged too.
    assert!(v["repository"]["filesystem"]["path"].is_string());
}

#[test]
fn defaults_fill_in_when_absent() {
    // A minimal spec: omit version, hookPlan, options entirely.
    let json = r#"{
        "operation": {"snapshotDelete": {"snapshotId": "x"}},
        "identity": {"username": "u", "hostname": "h", "sourcePath": "/p"},
        "repository": {"filesystem": {"path": "/repo"}},
        "targetRef": {"apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot", "name": "n", "namespace": "ns"}
    }"#;
    let spec: MoverWorkSpec = serde_json::from_str(json).unwrap();
    assert_eq!(spec.version, 2);
    assert_eq!(spec.options.progress_interval_secs, 5);
    assert_eq!(spec.options.operation_timeout_secs, None);
    assert!(spec.hook_plan.pre.is_empty());
}

// --- TargetRef.claimKey (#443) ----------------------------------------------

#[test]
fn target_ref_without_a_claim_key_still_decodes_and_stays_off_the_wire() {
    // Upgrade safety: a work-spec ConfigMap written by an older controller (and
    // still mounted by an in-flight Job) carries no `claimKey`. It must decode,
    // not error the mover out at startup.
    let old = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "name": "mydb-20260601",
        "namespace": "prod",
    });
    let decoded: TargetRef = serde_json::from_value(old).expect("old wire decodes");
    assert_eq!(decoded, sample_target());
    assert_eq!(decoded.claim_key, None);

    // …and an unset key is omitted, so every non-populator run's work spec is
    // byte-identical to what it was before #443.
    let v = serde_json::to_value(&decoded).unwrap();
    assert!(v.get("claimKey").is_none(), "{v}");
}

#[test]
fn target_ref_claim_key_round_trips_camel_cased() {
    let scoped = TargetRef {
        kind: "Restore".into(),
        claim_key: Some("data-0".into()),
        ..sample_target()
    };
    let v = serde_json::to_value(&scoped).unwrap();
    assert_eq!(v["claimKey"], "data-0");
    let back: TargetRef = serde_json::from_value(v).expect("round-trips");
    assert_eq!(back, scoped);
}

// --- Operation::repository_access: one answer per operation, every operation ---

/// One minimal instance of EVERY [`Operation`] variant, decoded from the wire
/// shape (`{ "<variant>": { ... } }`), paired with the access the operation must
/// connect with. A bootstrap appears twice — its access follows `readOnly`.
///
/// The `kind_str` coverage check in the test below is what makes this list
/// exhaustive in practice: a new variant that is not added here fails it.
fn every_operation_with_its_access() -> Vec<(Operation, RepositoryAccess)> {
    let anchor = serde_json::json!({ "sourcePath": "/pvc/db" });
    let fs = serde_json::json!({ "filesystem": { "path": "/repo" } });
    let restore = serde_json::json!({
        "source": { "snapshot": "k1" },
        "targetPath": "/restore",
        "anchor": anchor,
    });
    let mut partial = restore.clone();
    partial["paths"] = serde_json::json!(["docs"]);
    let bootstrap = |read_only: bool| {
        serde_json::json!({ "bootstrapRepository": {
            "autoCreate": false,
            "scanCatalog": false,
            "readOnly": read_only,
        } })
    };
    let fixtures = [
        (
            serde_json::json!({ "snapshot": { "sourcePath": "/data" } }),
            RepositoryAccess::ReadWrite,
        ),
        (
            serde_json::json!({ "restore": restore }),
            RepositoryAccess::ReadOnly,
        ),
        (
            serde_json::json!({ "partialRestore": partial }),
            RepositoryAccess::ReadOnly,
        ),
        (
            serde_json::json!({ "snapshotDelete": { "snapshotId": "k1", "anchor": anchor } }),
            RepositoryAccess::ReadWrite,
        ),
        (
            serde_json::json!({ "snapshotDeleteBatch": { "items": [] } }),
            RepositoryAccess::ReadWrite,
        ),
        (bootstrap(false), RepositoryAccess::ReadWrite),
        (bootstrap(true), RepositoryAccess::ReadOnly),
        (
            serde_json::json!({ "maintenance": {
                "mode": "quick", "owner": "kopiur/ns/repo", "takeoverPolicy": "Never",
            } }),
            RepositoryAccess::ReadWrite,
        ),
        (
            serde_json::json!({ "snapshotPin": { "snapshotId": "k1", "pin": true, "anchor": anchor } }),
            RepositoryAccess::ReadWrite,
        ),
        (
            serde_json::json!({ "verify": { "tier": { "quick": {} } } }),
            RepositoryAccess::ReadWrite,
        ),
        (
            serde_json::json!({ "replicate": { "destination": fs } }),
            RepositoryAccess::ReadWrite,
        ),
        (
            serde_json::json!({ "browseSession": {} }),
            RepositoryAccess::ReadOnly,
        ),
        (
            serde_json::to_value(Operation::SnapshotReplicate(sample_snapshot_replicate_op()))
                .expect("serialize snapshotReplicate"),
            RepositoryAccess::ReadOnly,
        ),
    ];
    fixtures
        .into_iter()
        .map(|(wire, access)| {
            let op: Operation = serde_json::from_value(wire.clone())
                .unwrap_or_else(|e| panic!("fixture {wire} must decode as an Operation: {e}"));
            (op, access)
        })
        .collect()
}

/// The populator-fanout flake was a restore connecting read-write through a
/// read-only repository mount. `Operation::repository_access` is now THE answer
/// for every operation — the mover connects by it and the controller derives
/// every read-only mount from it — and this pins the whole matrix, so changing
/// one operation's mode, or adding an operation, is a deliberate edit here.
#[test]
fn every_operation_connects_with_its_declared_repository_access() {
    let all = every_operation_with_its_access();
    let covered: std::collections::BTreeSet<&str> =
        all.iter().map(|(op, _)| op.kind_str()).collect();
    assert_eq!(
        covered,
        [
            "BootstrapRepository",
            "BrowseSession",
            "Maintenance",
            "PartialRestore",
            "Replicate",
            "Restore",
            "Snapshot",
            "SnapshotDelete",
            "SnapshotDeleteBatch",
            "SnapshotPin",
            "SnapshotReplicate",
            "Verify",
        ]
        .into_iter()
        .collect(),
        "every Operation variant needs a fixture here (and a decision in \
         `Operation::repository_access`)"
    );
    for (op, want) in &all {
        assert_eq!(
            op.repository_access(),
            *want,
            "{} must connect {want:?}",
            op.kind_str()
        );
        // The pairing the bug broke: a read-only mount only ever under a
        // read-only connect.
        assert!(
            !op.repository_access().mounts_read_only()
                || op.repository_access().connects_read_only(),
            "{}: a read-only mount under a read-write connect",
            op.kind_str()
        );
    }
    // The reader flows are exactly the ones that may mount read-only.
    assert_eq!(RestoreOp::REPOSITORY_ACCESS, RepositoryAccess::ReadOnly);
    assert_eq!(
        SnapshotReplicateOp::SOURCE_ACCESS,
        RepositoryAccess::ReadOnly
    );
    assert_eq!(
        BrowseSessionOp::REPOSITORY_ACCESS,
        RepositoryAccess::ReadOnly
    );
    assert_eq!(SeedOpSpec::SOURCE_ACCESS, RepositoryAccess::ReadOnly);
}
