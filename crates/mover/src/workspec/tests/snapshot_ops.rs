//! The snapshot, snapshot-pin wire shapes and the `SnapshotAnchor` identity
//! fields (M0a).

use super::*;

#[test]
fn resolved_identity_source_spec_is_user_host_path() {
    // The `username@hostname:path` form is what a snapshot is recorded under and
    // what `snapshot verify --sources` matches against (issue #250), so it must
    // reassemble the three components in exactly that shape.
    assert_eq!(sample_identity().source_spec(), "mydb@prod:/pvc/mydb");
}

#[test]
fn backup_roundtrip() {
    let mut tags = BTreeMap::new();
    tags.insert("app".into(), "mydb".into());
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Snapshot(SnapshotOp {
            stdin: None,
            source_path: "/data".into(),
            tags,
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
        hook_plan: HookPlanSummary {
            pre: vec!["fsfreeze".into()],
            post: vec!["fsunfreeze".into()],
        },
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "Snapshot");
}

#[test]
fn snapshot_op_create_knobs_roundtrip_wire_shape_and_map_to_kopia() {
    // M4 flag sweep (issue #216 category sweep): failFast/uploadLimitMb/
    // description round-trip on the wire, serialize under their camelCase
    // names, and `create_options()` carries them into the kopia client's
    // `SnapshotCreateOptions` unchanged.
    let op = SnapshotOp {
        stdin: None,
        source_path: "/data".into(),
        tags: BTreeMap::new(),
        policy: Default::default(),
        fail_fast: Some(true),
        upload_limit_mb: Some(250),
        description: Some("pre-upgrade snapshot".into()),
        force_hash_percent: Some(100),
        create_extra_args: vec!["--log-level=debug".into()],
    };
    let json = serde_json::to_value(&op).unwrap();
    assert_eq!(json["failFast"], true);
    assert_eq!(json["uploadLimitMb"], 250);
    assert_eq!(json["description"], "pre-upgrade snapshot");
    assert_eq!(json["forceHashPercent"], 100);
    assert_eq!(json["createExtraArgs"][0], "--log-level=debug");
    let reparsed: SnapshotOp = serde_json::from_value(json).unwrap();
    assert_eq!(reparsed, op);
    assert_eq!(
        op.create_options(),
        kopiur_kopia::SnapshotCreateOptions {
            fail_fast: Some(true),
            upload_limit_mb: Some(250),
            description: Some("pre-upgrade snapshot".into()),
            force_hash_percent: Some(100),
            extra_args: vec!["--log-level=debug".into()],
        }
    );
}

#[test]
fn snapshot_op_old_wire_decodes_with_m4_fields_defaulted() {
    // A work-spec ConfigMap written before M4 (just sourcePath/tags/policy)
    // must still decode — `#[serde(default)]` on every new field is the
    // guard, and the all-None result reproduces the pre-M4 `snapshot create`
    // argv exactly (SnapshotCreateOptions::default()).
    let legacy = serde_json::json!({
        "sourcePath": "/data",
        "tags": {"app": "mydb"},
    });
    let op: SnapshotOp = serde_json::from_value(legacy).expect("legacy snapshot op decodes");
    assert_eq!(op.fail_fast, None);
    assert_eq!(op.upload_limit_mb, None);
    assert_eq!(op.description, None);
    assert_eq!(op.force_hash_percent, None);
    assert!(op.create_extra_args.is_empty());
    assert_eq!(
        op.create_options(),
        kopiur_kopia::SnapshotCreateOptions::default()
    );
}

// --- §13(c) snapshot-pin op ---

#[test]
fn snapshot_pin_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::SnapshotPin(SnapshotPinOp {
            snapshot_id: "k123".into(),
            pin: true,
            anchor: SnapshotAnchor {
                source_path: "/pvc/db".into(),
                start_time: Some("2026-06-19T05:54:19Z".into()),
                username: None,
                hostname: None,
            },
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
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "SnapshotPin");
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["operation"]["snapshotPin"]["snapshotId"], "k123");
    assert_eq!(v["operation"]["snapshotPin"]["pin"], true);
    // Anchors flow externally as camelCase under the op payload.
    assert_eq!(
        v["operation"]["snapshotPin"]["anchor"]["sourcePath"],
        "/pvc/db"
    );
    // An old work spec without the anchor still deserializes (defaulted).
    let legacy = r#"{"snapshotId":"k123","pin":false}"#;
    let parsed: SnapshotPinOp = serde_json::from_str(legacy).unwrap();
    assert!(parsed.anchor.is_empty());
}

// --- M0a: SnapshotAnchor identity fields (cross-identity delete/verify hazard) ---

#[test]
fn snapshot_anchor_without_identity_fields_still_deserializes() {
    // Work-spec JSON stamped before this fix carries no username/hostname —
    // must still decode, with the matchers then falling back to path-only.
    let legacy = serde_json::json!({
        "sourcePath": "/pvc/db",
        "startTime": "2026-06-19T05:54:19Z",
    });
    let anchor: SnapshotAnchor = serde_json::from_value(legacy).expect("legacy anchor decodes");
    assert_eq!(anchor.source_path, "/pvc/db");
    assert!(anchor.username.is_none());
    assert!(anchor.hostname.is_none());
    assert_eq!(anchor.identity_filter(), None);
    // `is_empty()` is unaffected by the new fields — it still only reflects
    // whether there's a path/time to anchor on at all.
    assert!(!anchor.is_empty());
}

#[test]
fn snapshot_anchor_identity_fields_roundtrip() {
    let anchor = SnapshotAnchor {
        source_path: "/pvc/db".into(),
        start_time: Some("2026-06-19T05:54:19Z".into()),
        username: Some("app".into()),
        hostname: Some("cluster-a".into()),
    };
    let v = serde_json::to_value(&anchor).unwrap();
    assert_eq!(v["sourcePath"], "/pvc/db");
    assert_eq!(v["username"], "app");
    assert_eq!(v["hostname"], "cluster-a");
    let back: SnapshotAnchor = serde_json::from_value(v).unwrap();
    assert_eq!(back, anchor);
    assert_eq!(anchor.identity_filter(), Some(("app", "cluster-a")));
}

#[test]
fn snapshot_anchor_identity_filter_requires_both_halves() {
    // A half-populated anchor (shouldn't happen from a real producer, but the
    // helper must not silently treat one known half as a match) yields no
    // filter — same as a fully-legacy anchor, so matching stays path-only.
    let half = SnapshotAnchor {
        source_path: "/pvc/db".into(),
        start_time: None,
        username: Some("app".into()),
        hostname: None,
    };
    assert_eq!(half.identity_filter(), None);
}
