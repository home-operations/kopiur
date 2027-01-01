//! The verify op (§4): quick and deep wire shapes, the stamp key (#456),
//! and the quick tuning knobs.

use super::*;

// --- §4 verify op ---

#[test]
fn verify_quick_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Verify(VerifyOp {
            tier: VerifyTier::Quick(QuickVerify {
                verify_files_percent: Some(10),
                max_errors: Some(3),
                parallel: None,
                file_parallelism: None,
                file_queue_length: None,
            }),
            success_expr: Some("stats.files > 0 && stats.errors == 0".into()),
            repository_key: None,
            stamp_key: None,
        }),
        identity: sample_identity(),
        repository: DirectConnect::S3 {
            bucket: "b".into(),
            endpoint: None,
            prefix: None,
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            ca_bundle_pem: None,
        }
        .into(),
        target_ref: TargetRef {
            kind: "SnapshotPolicy".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    assert_eq!(spec.operation.kind_str(), "Verify");
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    // Externally tagged tier: { "verify": { "tier": { "quick": {...} } } }.
    assert_eq!(
        v["operation"]["verify"]["tier"]["quick"]["verifyFilesPercent"],
        10
    );
    assert_eq!(
        v["operation"]["verify"]["successExpr"],
        "stats.files > 0 && stats.errors == 0"
    );
    // Single-repo golden byte: no repositoryKey key at all when None.
    assert!(
        v["operation"]["verify"].get("repositoryKey").is_none(),
        "repository_key: None must elide"
    );
    // The quick tier maps to the kopia client VerifyOptions.
    if let Operation::Verify(op) = &spec.operation {
        assert_eq!(op.tier.kind_str(), "quick");
        if let VerifyTier::Quick(q) = &op.tier {
            let kopia = q.to_kopia();
            assert_eq!(kopia.verify_files_percent, Some(10));
            assert_eq!(kopia.max_errors, Some(3));
        } else {
            panic!("expected quick tier");
        }
    } else {
        panic!("expected verify op");
    }
}

#[test]
fn verify_deep_roundtrip_and_wire_shape() {
    let spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Verify(VerifyOp {
            tier: VerifyTier::Deep(DeepVerify {
                scratch_path: "/scratch".into(),
                snapshot_id: Some("k99".into()),
                parallel: None,
            }),
            success_expr: None,
            repository_key: Some("Repository/backups/nas".into()),
            stamp_key: None,
        }),
        identity: sample_identity(),
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: TargetRef {
            kind: "SnapshotPolicy".into(),
            ..sample_target()
        },
        hook_plan: HookPlanSummary::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    };
    assert_eq!(roundtrip(&spec), spec);
    let v: serde_json::Value = serde_json::to_value(&spec).unwrap();
    assert_eq!(
        v["operation"]["verify"]["tier"]["deep"]["scratchPath"],
        "/scratch"
    );
    assert_eq!(
        v["operation"]["verify"]["tier"]["deep"]["snapshotId"],
        "k99"
    );
    // Multi-repo: the per-repo key rides the wire camelCased.
    assert_eq!(
        v["operation"]["verify"]["repositoryKey"],
        "Repository/backups/nas"
    );
    if let Operation::Verify(op) = &spec.operation {
        assert_eq!(op.tier.kind_str(), "deep");
    } else {
        panic!("expected verify op");
    }
}

// --- #456: the (repository x member) stamp key ---

#[test]
fn verify_stamp_key_roundtrips_in_every_shape_and_old_wire_json_still_decodes() {
    // A NEW field, never a reinterpretation of `repositoryKey`: that one also
    // drives the Job's repo_tag6 name segment, its verify-repo label value and
    // the projected-credentials prefix.
    for (repository_key, stamp_key) in [
        (None, None),
        (
            Some("Repository/backups/nas"),
            Some("Repository/backups/nas"),
        ),
        (None, Some("#a1b2c3")),
        (
            Some("Repository/backups/nas"),
            Some("Repository/backups/nas#a1b2c3"),
        ),
    ] {
        let op = VerifyOp {
            tier: VerifyTier::Deep(DeepVerify {
                scratch_path: "/scratch".into(),
                snapshot_id: None,
                parallel: None,
            }),
            success_expr: None,
            repository_key: repository_key.map(str::to_string),
            stamp_key: stamp_key.map(str::to_string),
        };
        let v: serde_json::Value = serde_json::to_value(&op).unwrap();
        match stamp_key {
            Some(k) => assert_eq!(v["stampKey"], k, "camelCased on the wire"),
            None => assert!(
                v.get("stampKey").is_none(),
                "an absent stamp key must not appear on the wire (old-shape parity)"
            ),
        }
        assert_eq!(serde_json::from_value::<VerifyOp>(v).unwrap(), op);
    }

    // A Job minted before #456 carries no `stampKey` at all; its embedded work
    // spec must still decode on the upgraded mover.
    let old = r#"{"tier":{"quick":{}},"repositoryKey":"Repository/backups/nas"}"#;
    let parsed: VerifyOp = serde_json::from_str(old).unwrap();
    assert_eq!(parsed.stamp_key, None);
    assert_eq!(
        parsed.repository_key.as_deref(),
        Some("Repository/backups/nas")
    );
}

// --- M3 (issue #216 category sweep): quick tuning knobs + deep restore parallelism ---

#[test]
fn quick_verify_tuning_knobs_roundtrip_and_map_to_kopia() {
    let q = QuickVerify {
        verify_files_percent: Some(10),
        max_errors: Some(1),
        parallel: Some(2),
        file_parallelism: Some(4),
        file_queue_length: Some(100),
    };
    let v: serde_json::Value = serde_json::to_value(&q).unwrap();
    assert_eq!(v["parallel"], 2);
    assert_eq!(v["fileParallelism"], 4);
    assert_eq!(v["fileQueueLength"], 100);
    let reparsed: QuickVerify = serde_json::from_value(v).unwrap();
    assert_eq!(reparsed, q);

    let kopia = q.to_kopia();
    assert_eq!(kopia.parallel, Some(2));
    assert_eq!(kopia.file_parallelism, Some(4));
    assert_eq!(kopia.file_queue_length, Some(100));
}

#[test]
fn quick_verify_old_wire_json_without_new_knobs_still_decodes() {
    // Pre-M3 work-spec ConfigMaps only ever carried these three keys. A mover
    // upgraded ahead of a controller still writing the old shape must not wedge.
    let old = r#"{"verifyFilesPercent":10,"maxErrors":3}"#;
    let parsed: QuickVerify = serde_json::from_str(old).unwrap();
    assert_eq!(parsed.verify_files_percent, Some(10));
    assert_eq!(parsed.max_errors, Some(3));
    assert!(parsed.parallel.is_none());
    assert!(parsed.file_parallelism.is_none());
    assert!(parsed.file_queue_length.is_none());
}

#[test]
fn deep_verify_parallel_roundtrips_and_old_wire_json_still_decodes() {
    let d = DeepVerify {
        scratch_path: "/scratch".into(),
        snapshot_id: Some("k1".into()),
        parallel: Some(2),
    };
    let v: serde_json::Value = serde_json::to_value(&d).unwrap();
    assert_eq!(v["parallel"], 2);
    let reparsed: DeepVerify = serde_json::from_value(v).unwrap();
    assert_eq!(reparsed, d);

    // Pre-M3 work-spec ConfigMaps had no `parallel` key.
    let old = r#"{"scratchPath":"/scratch","snapshotId":"k1"}"#;
    let parsed: DeepVerify = serde_json::from_str(old).unwrap();
    assert_eq!(parsed.scratch_path, "/scratch");
    assert!(parsed.parallel.is_none());
}
