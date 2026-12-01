use super::*;

#[test]
fn build_backup_run_maps_snapshot_create_knobs_and_keeps_them_off_policy_args() {
    // M4 flag sweep (issue #216 category sweep): `failFast`/`limitMb` (the
    // recipe's `SnapshotPolicy.spec.{errorHandling,upload}`) and `description`
    // (this run's `Snapshot.spec`) all land on `SnapshotOp` — they are
    // `snapshot create` argv flags, not `policy set` knobs, so they must NOT
    // appear on `op.policy` (`PolicyArgsSpec`).
    use kopiur_api::snapshot_policy::{ErrorHandling, PvcSource, Source, Upload};
    let mut cfg = config_with_source(
        "pg",
        Source {
            pvc: Some(PvcSource {
                name: "pg-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    cfg.spec.error_handling = Some(ErrorHandling {
        fail_fast: true,
        ..Default::default()
    });
    cfg.spec.upload = Some(Upload {
        limit_mb: Some(250),
        ..Default::default()
    });
    let mut backup = dummy_backup();
    backup.spec.description = Some("pre-upgrade snapshot".into());
    let repo = resolved_s3_repo();
    let (ws, _source_volume, _repo, _creds) =
        build_backup_run(&backup, &cfg, &repo, "ns", "pg").unwrap();
    let op = match &ws.operation {
        Operation::Snapshot(op) => op,
        other => panic!("expected a Snapshot op, got {}", other.kind_str()),
    };
    assert_eq!(op.fail_fast, Some(true));
    assert_eq!(op.upload_limit_mb, Some(250));
    assert_eq!(op.description.as_deref(), Some("pre-upgrade snapshot"));

    // The non-leak guard: `PolicyArgsSpec` structurally has no failFast/limitMb
    // fields, and this proves it at the JSON boundary too.
    let policy_json = serde_json::to_value(&op.policy).unwrap();
    assert!(policy_json.get("failFast").is_none());
    assert!(policy_json.get("limitMb").is_none());

    // Absent errorHandling/upload/description ⇒ None on SnapshotOp (kopia's
    // own defaults, today's argv).
    let (ws2, ..) = build_backup_run(
        &dummy_backup(),
        &config_with_source(
            "pg2",
            Source {
                pvc: Some(PvcSource {
                    name: "pg-data".into(),
                }),
                pvc_selector: None,
                nfs: None,
                source_path_override: None,
                source_path_strategy: None,
                ..Default::default()
            },
        ),
        &repo,
        "ns",
        "pg2",
    )
    .unwrap();
    match &ws2.operation {
        Operation::Snapshot(op2) => {
            assert_eq!(op2.fail_fast, None);
            assert_eq!(op2.upload_limit_mb, None);
            assert_eq!(op2.description, None);
        }
        other => panic!("expected a Snapshot op, got {}", other.kind_str()),
    }
}

#[test]
fn an_unpinned_snapshot_against_a_selector_policy_names_the_fix_not_a_bug_report() {
    use kopiur_api::snapshot_policy::{PvcSelector, Source};
    // #346 as users actually hit it. The old code matched `(&source.pvc,
    // &source.nfs)`, so a pvcSelector fell into the `_` arm and produced
    // "invariant violated ... This is likely a bug in kopiur — please report
    // it". The previous version of THIS test asserted only `is_err()`, and its
    // comment claimed the webhook rejected selectors earlier, which was false —
    // `validate_source` accepted them. So the whole bug sat behind a green test.
    let cfg = config_with_source(
        "x",
        Source {
            pvc: None,
            pvc_selector: Some(PvcSelector {
                namespace_selector: None,
                label_selector: None,
            }),
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let err = build_backup_run(&dummy_backup(), &cfg, &repo, "ns", "x")
        .expect_err("an unpinned Snapshot against a selector policy cannot run");
    let msg = err.to_string();
    assert!(
        !msg.contains("invariant violated"),
        "this is a user configuration problem, not a kopiur bug: {msg}"
    );
    assert!(msg.contains("pvcSelector"), "must name the cause: {msg}");
    assert!(msg.contains("snapshot now"), "must name the fix: {msg}");
}

#[test]
fn a_pinned_snapshot_against_a_selector_policy_builds_its_own_pvc_mount() {
    use kopiur_api::snapshot_policy::{PvcSelector, Source, SourcePathStrategy};
    // The other half: with `spec.source` naming the PVC, a selector policy
    // builds an ordinary single-PVC run — which is the whole design.
    let cfg = config_with_source(
        "x",
        Source {
            pvc: None,
            pvc_selector: Some(PvcSelector {
                namespace_selector: None,
                label_selector: None,
            }),
            nfs: None,
            source_path_override: None,
            source_path_strategy: Some(SourcePathStrategy::PvcNamespacedName),
            ..Default::default()
        },
    );
    let mut backup = dummy_backup();
    backup.spec.source = Some(kopiur_api::SnapshotSourceRef {
        source_index: 0,
        target: kopiur_api::SnapshotSourceTarget::Pvc(kopiur_api::PvcTargetRef {
            namespace: "web".into(),
            name: "assets".into(),
        }),
        group: None,
    });
    let repo = resolved_s3_repo();
    let (ws, mount, _repo_vol, _creds) =
        build_backup_run(&backup, &cfg, &repo, "ns", "x").expect("builds");
    let mount = mount.expect("a PVC source always mounts something");
    assert_eq!(mount.mount_path, "/pvc/web/assets");
    match &ws.operation {
        Operation::Snapshot(op) => assert_eq!(op.source_path, "/pvc/web/assets"),
        other => panic!("expected a Snapshot op, got {}", other.kind_str()),
    }
}
