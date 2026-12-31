//! The replicate op (§13(d)) and the snapshot-replication op (M4).

use super::*;

// --- §13(d) replicate op ---

#[test]
fn replicate_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Replicate(ReplicateOp {
            destination: DirectConnect::S3 {
                bucket: "mirror".into(),
                endpoint: Some("https://offsite".into()),
                prefix: None,
                region: Some("us-east-1".into()),
                disable_tls: false,
                disable_tls_verification: false,
                ambient_credentials: false,
                ca_bundle_pem: None,
            },
            delete_extra: true,
            parallel: Some(8),
            must_exist: Some(false),
            times: Some(true),
            update: Some(false),
            max_download_speed_bytes_per_second: Some(1_000_000),
            max_upload_speed_bytes_per_second: Some(500_000),
        }),
        // The source repository the mover connects to.
        identity: ResolvedIdentity {
            username: "kopiur-replication".into(),
            hostname: "prod".into(),
            source_path: String::new(),
        },
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: TargetRef {
            kind: "RepositoryReplication".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "Replicate");
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    // Externally tagged: { "replicate": { "destination": { "s3": {...} }, ... } }.
    assert_eq!(
        v["operation"]["replicate"]["destination"]["s3"]["bucket"],
        "mirror"
    );
    assert_eq!(v["operation"]["replicate"]["deleteExtra"], true);
    assert_eq!(v["operation"]["replicate"]["parallel"], 8);
    assert_eq!(v["operation"]["replicate"]["mustExist"], false);
    assert_eq!(v["operation"]["replicate"]["times"], true);
    assert_eq!(v["operation"]["replicate"]["update"], false);
    assert_eq!(
        v["operation"]["replicate"]["maxDownloadSpeedBytesPerSecond"],
        1_000_000
    );
    assert_eq!(
        v["operation"]["replicate"]["maxUploadSpeedBytesPerSecond"],
        500_000
    );
    // The destination converts to the kopia client connect spec.
    if let Operation::Replicate(op) = &spec.operation {
        assert_eq!(
            op.destination.to_connect_spec(),
            kopiur_kopia::ConnectSpec::S3 {
                bucket: "mirror".into(),
                endpoint: Some("https://offsite".into()),
                prefix: None,
                region: Some("us-east-1".into()),
                disable_tls: false,
                disable_tls_verification: false,
                ambient_credentials: false,
                root_ca_pem: None,
            }
        );
        // #216 controller-glue guard: every new op field reaches the kopia
        // client's SyncToOptions — no dormant plumbing.
        assert_eq!(
            op.sync_options(),
            kopiur_kopia::SyncToOptions {
                parallel: Some(8),
                delete_extra: true,
                must_exist: Some(false),
                times: Some(true),
                update: Some(false),
                max_download_speed_bytes_per_second: Some(1_000_000),
                max_upload_speed_bytes_per_second: Some(500_000),
            }
        );
    } else {
        panic!("expected replicate op");
    }
}

#[test]
fn replicate_op_old_wire_decodes_with_sync_fields_defaulted() {
    // #216: a work-spec ConfigMap written before `sync` tuning existed (just
    // `destination` + `deleteExtra`) must still decode — the mover pairs one
    // controller+mover image per Job, but old ConfigMaps can persist across a
    // rolling restart. `#[serde(default)]` on every new field is the guard.
    let legacy = serde_json::json!({
        "destination": { "filesystem": { "path": "/mirror" } },
        "deleteExtra": true,
    });
    let op: ReplicateOp = serde_json::from_value(legacy).expect("legacy replicate op decodes");
    assert!(op.delete_extra);
    assert_eq!(op.parallel, None);
    assert_eq!(op.must_exist, None);
    assert_eq!(op.times, None);
    assert_eq!(op.update, None);
    assert_eq!(op.max_download_speed_bytes_per_second, None);
    assert_eq!(op.max_upload_speed_bytes_per_second, None);
    // All-None sync fields reproduce today's SyncToOptions exactly.
    assert_eq!(
        op.sync_options(),
        kopiur_kopia::SyncToOptions {
            delete_extra: true,
            ..Default::default()
        }
    );
}

// --- snapshot replication op (SnapshotReplication CRD, M4) ---

#[test]
fn snapshot_replicate_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 2,
        operation: Operation::SnapshotReplicate(sample_snapshot_replicate_op()),
        identity: sample_identity(),
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: TargetRef {
            api_version: "kopiur.home-operations.com/v1alpha1".into(),
            kind: "SnapshotReplication".into(),
            name: "offsite-mirror".into(),
            namespace: "backups".into(),
            claim_key: None,
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "SnapshotReplicate");

    // Externally tagged, camelCase wire shape — typed via the JSON path, the
    // same way the cluster parses it.
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    let op = &v["operation"]["snapshotReplicate"];
    assert_eq!(op["destination"]["s3"]["bucket"], "offsite");
    assert_eq!(op["destinationRepository"]["kind"], "ClusterRepository");
    assert_eq!(op["destinationRepository"]["uid"], "dest-uid-1");
    assert!(op["destinationRepository"].get("namespace").is_none());
    assert_eq!(op["sourceRepository"]["name"], "nas-primary");
    assert_eq!(op["sourceRepository"]["namespace"], "backups");
    assert_eq!(op["include"][0]["username"], "my*");
    assert!(op["include"][0].get("hostname").is_none());
    assert_eq!(op["exclude"][0]["hostname"], "staging");
    assert_eq!(op["latestOnly"], true);
    assert_eq!(op["parallel"], 4);
    assert_eq!(op["policies"], "copy");
    // Pruning is externally tagged: { "retention": { "keepDaily": 7, ... } }.
    assert_eq!(op["pruning"]["retention"]["keepDaily"], 7);
    assert_eq!(op["pruning"]["retention"]["keepWeekly"], 4);
    assert!(op["pruning"]["retention"].get("keepLatest").is_none());
    // The DESTINATION-side cap rides the op (the source's rides the work spec's
    // own `throttle`): two connections, two blocks, camelCase, unset knobs elided.
    assert_eq!(op["destinationThrottle"]["uploadBytesPerSecond"], 5242880);
    assert_eq!(op["destinationThrottle"]["writeOpsPerSecond"], 50);
    assert!(
        op["destinationThrottle"]
            .get("downloadBytesPerSecond")
            .is_none(),
        "unset dest knobs are elided: {op}"
    );
}

#[test]
fn snapshot_replicate_empty_destination_throttle_is_elided_from_the_wire() {
    // The common case must not grow a key: an all-None dest throttle is the
    // mover's "skip `throttle set`" signal, so it serializes to nothing at all.
    let op = SnapshotReplicateOp {
        destination_throttle: ThrottleSpec::default(),
        ..sample_snapshot_replicate_op()
    };
    let v = serde_json::to_value(&op).unwrap();
    assert!(
        v.get("destinationThrottle").is_none(),
        "an empty dest throttle is elided: {v}"
    );
}

#[test]
fn snapshot_replicate_pruning_marker_variants_roundtrip() {
    // The empty marker sub-objects round-trip as `{ "none": {} }` /
    // `{ "mirrorSource": {} }` (external tagging; future knobs slot in).
    for (pruning, key) in [
        (PruningSpec::None(NoPruningSpec {}), "none"),
        (
            PruningSpec::MirrorSource(MirrorSourcePruningSpec {}),
            "mirrorSource",
        ),
    ] {
        let v = serde_json::to_value(&pruning).unwrap();
        assert_eq!(v[key], serde_json::json!({}), "{key}: {v}");
        let back: PruningSpec = serde_json::from_value(v).unwrap();
        assert_eq!(back, pruning);
    }
    assert!(PruningSpec::default().is_none());
}

#[test]
fn snapshot_replicate_old_wire_decodes_with_selection_and_pruning_defaulted() {
    // A minimal wire payload (just the repository blocks) must decode with
    // every optional knob at its default: include/exclude empty, full history,
    // policies none, pruning none — serde(default) is the guard.
    let legacy = serde_json::json!({
        "destination": { "filesystem": { "path": "/mirror" } },
        "destinationRepository": { "kind": "Repository", "name": "offsite", "uid": "u1" },
        "sourceRepository": { "kind": "Repository", "name": "nas" },
    });
    let op: SnapshotReplicateOp =
        serde_json::from_value(legacy).expect("minimal snapshot-replicate op decodes");
    assert!(op.include.is_empty());
    assert!(op.exclude.is_empty());
    assert!(!op.latest_only);
    assert_eq!(op.parallel, None);
    assert_eq!(op.policies, PolicyCopyModeSpec::None);
    assert!(op.pruning.is_none());
    assert_eq!(op.destination_repository.namespace, None);
    assert_eq!(op.source_repository.namespace, None);
    // A spec stamped before `destinationThrottle` existed decodes to an empty
    // block — i.e. an old controller driving a new mover leaves the destination
    // uncapped rather than failing to decode.
    assert!(op.destination_throttle.is_empty());
}

#[test]
fn policy_copy_mode_maps_every_variant_to_the_kopia_mode() {
    // Exhaustive mapping — kopia's own default for --policies is TRUE, so the
    // None arm rendering an explicit --no-policies downstream depends on this
    // mapping never silently dropping a variant.
    use kopiur_kopia::MigratePolicies;
    assert_eq!(PolicyCopyModeSpec::None.to_kopia(), MigratePolicies::None);
    assert_eq!(PolicyCopyModeSpec::Copy.to_kopia(), MigratePolicies::Copy);
    assert_eq!(
        PolicyCopyModeSpec::CopyOverwrite.to_kopia(),
        MigratePolicies::CopyOverwrite
    );
    // Wire values are camelCase strings.
    assert_eq!(
        serde_json::to_value(PolicyCopyModeSpec::CopyOverwrite).unwrap(),
        "copyOverwrite"
    );
}

#[test]
fn replication_retention_maps_onto_the_api_gfs_policy_field_for_field() {
    let spec = ReplicationRetentionSpec {
        keep_latest: Some(1),
        keep_hourly: Some(2),
        keep_daily: Some(3),
        keep_weekly: Some(4),
        keep_monthly: Some(5),
        keep_annual: Some(6),
    };
    let r = spec.to_retention();
    assert_eq!(r.keep_latest, Some(1));
    assert_eq!(r.keep_hourly, Some(2));
    assert_eq!(r.keep_daily, Some(3));
    assert_eq!(r.keep_weekly, Some(4));
    assert_eq!(r.keep_monthly, Some(5));
    assert_eq!(r.keep_annual, Some(6));
}
