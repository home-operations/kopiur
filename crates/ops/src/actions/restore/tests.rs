use super::*;
use chrono::TimeZone;
use kopiur_api::common::RepositoryKind;
use kopiur_api::common::{ObjectRef, PvcAccessMode};
use kopiur_api::restore::{FromPolicy, IdentitySource, PvcTemplate};
use kopiur_api::{OnMissingSnapshot, PopulatorTarget};

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 11, 3, 0, 12).unwrap()
}

/// A bare snapshot-into-existing-PVC request; each test overrides the one
/// field it is about.
fn req() -> RestoreRequest {
    RestoreRequest {
        source: RestoreSource::SnapshotRef(ObjectRef {
            name: "snap1".into(),
            namespace: None,
        }),
        target: RestoreTarget::PvcRef(ObjectRef {
            name: "data".into(),
            namespace: None,
        }),
        repository: None,
        options: None,
        selection: None,
        policy: None,
        credential_projection: false,
        failure_policy: None,
        name: None,
    }
}

#[test]
fn every_source_target_combination_builds_the_right_enums() {
    let sources = [
        RestoreSource::SnapshotRef(ObjectRef {
            name: "snap1".into(),
            namespace: None,
        }),
        RestoreSource::FromPolicy(FromPolicy {
            name: "pol1".into(),
            namespace: None,
            as_of: None,
            offset: 0,
            source_path: None,
        }),
        RestoreSource::Identity(IdentitySource {
            username: "u".into(),
            hostname: "h".into(),
            source_path: Some("/data".into()),
            snapshot_id: None,
            as_of: None,
            offset: None,
        }),
    ];
    let targets = [
        RestoreTarget::PvcRef(ObjectRef {
            name: "existing".into(),
            namespace: None,
        }),
        RestoreTarget::Pvc(PvcTemplate {
            name: "fresh".into(),
            storage_class_name: None,
            capacity: Some("1Gi".into()),
            access_modes: vec![],
        }),
        RestoreTarget::Populator(PopulatorTarget {}),
    ];
    for source in &sources {
        for target in &targets {
            let r = RestoreRequest {
                source: source.clone(),
                target: target.clone(),
                ..req()
            };
            let restore = build_restore(&r, "media", at());
            assert_eq!(restore.spec.source.kind_str(), source.kind_str());
            assert_eq!(restore.spec.target.kind_str(), target.kind_str());
            // Round-trip through JSON (the cluster's encoding).
            let wire = serde_json::to_value(&restore).unwrap();
            let reparsed: Restore = serde_json::from_value(wire).unwrap();
            assert_eq!(reparsed.spec, restore.spec);
        }
    }
}

#[test]
fn the_default_name_tokenizes_every_source_kind() {
    for (source, expected) in [
        (
            RestoreSource::SnapshotRef(ObjectRef {
                name: "snap1".into(),
                namespace: None,
            }),
            "restore-snap1-20260611030012",
        ),
        (
            RestoreSource::FromPolicy(FromPolicy {
                name: "pol1".into(),
                namespace: None,
                as_of: None,
                offset: 0,
                source_path: None,
            }),
            "restore-pol1-20260611030012",
        ),
        (
            RestoreSource::Identity(IdentitySource {
                username: "pg".into(),
                hostname: "media".into(),
                source_path: None,
                snapshot_id: None,
                as_of: None,
                offset: None,
            }),
            "restore-pg-20260611030012",
        ),
    ] {
        let r = RestoreRequest { source, ..req() };
        let restore = build_restore(&r, "media", at());
        assert_eq!(restore.metadata.name.as_deref(), Some(expected));
    }
}

/// A request with EVERY field set, for the two "no field dropped" sweeps.
/// They are split so the second one's 13 option asserts don't compound the
/// first's cognitive complexity.
fn full_request() -> RestoreRequest {
    RestoreRequest {
        source: RestoreSource::FromPolicy(FromPolicy {
            name: "pol1".into(),
            namespace: Some("other".into()),
            as_of: Some("2026-06-01T00:00:00Z".into()),
            offset: 2,
            source_path: Some("/pvc/postgres-data".into()),
        }),
        target: RestoreTarget::Pvc(PvcTemplate {
            name: "fresh".into(),
            storage_class_name: Some("fast".into()),
            capacity: Some("10Gi".into()),
            access_modes: vec![PvcAccessMode::ReadWriteOnce, PvcAccessMode::ReadOnlyMany],
        }),
        repository: Some(RepositoryRef {
            kind: RepositoryKind::ClusterRepository,
            name: "nas".into(),
            namespace: None,
        }),
        options: Some(RestoreOptions {
            enable_file_deletion: true,
            ignore_permission_errors: Some(false),
            write_files_atomically: Some(true),
            parallel: Some(4),
            write_sparse_files: Some(true),
            skip_owners: Some(true),
            skip_permissions: Some(false),
            skip_times: Some(true),
            overwrite_files: Some(false),
            overwrite_directories: Some(false),
            overwrite_symlinks: Some(true),
            ignore_errors: Some(false),
            skip_existing: Some(true),
        }),
        selection: Some(PathSelection {
            paths: vec!["docs/report.odt".into(), "music/album".into()],
        }),
        policy: Some(RestorePolicy {
            on_missing_snapshot: Some(OnMissingSnapshot::Continue),
            wait_timeout: Some("5m".into()),
            ..Default::default()
        }),
        credential_projection: true,
        failure_policy: Some(FailurePolicy {
            backoff_limit: Some(1),
            active_deadline_seconds: Some(600),
            pod_startup_deadline_seconds: Some(300),
        }),
        name: Some("my-restore".into()),
    }
}

#[test]
fn every_request_field_lands_in_the_spec() {
    // The restore-options-dropped bug class: EVERY field must round-trip.
    let wire = serde_json::to_value(build_restore(&full_request(), "media", at())).unwrap();
    assert_eq!(wire["metadata"]["name"], "my-restore");
    assert_eq!(wire["metadata"]["namespace"], "media");
    let spec = &wire["spec"];
    assert_eq!(spec["source"]["fromPolicy"]["name"], "pol1");
    assert_eq!(spec["source"]["fromPolicy"]["namespace"], "other");
    assert_eq!(spec["source"]["fromPolicy"]["asOf"], "2026-06-01T00:00:00Z");
    assert_eq!(spec["source"]["fromPolicy"]["offset"], 2);
    assert_eq!(
        spec["source"]["fromPolicy"]["sourcePath"],
        "/pvc/postgres-data"
    );
    assert_eq!(spec["target"]["pvc"]["name"], "fresh");
    assert_eq!(spec["target"]["pvc"]["capacity"], "10Gi");
    assert_eq!(spec["target"]["pvc"]["storageClassName"], "fast");
    assert_eq!(
        spec["target"]["pvc"]["accessModes"],
        serde_json::json!(["ReadWriteOnce", "ReadOnlyMany"])
    );
    assert_eq!(spec["policy"]["onMissingSnapshot"], "Continue");
    assert_eq!(spec["policy"]["waitTimeout"], "5m");
    assert_eq!(spec["failurePolicy"]["backoffLimit"], 1);
    assert_eq!(spec["failurePolicy"]["activeDeadlineSeconds"], 600);
    assert_eq!(spec["failurePolicy"]["podStartupDeadlineSeconds"], 300);
    assert_eq!(spec["repository"]["kind"], "ClusterRepository");
    assert_eq!(spec["repository"]["name"], "nas");
    assert_eq!(spec["credentialProjection"]["enabled"], true);
    assert_eq!(
        spec["selection"]["paths"],
        serde_json::json!(["docs/report.odt", "music/album"])
    );
}

/// The same sweep for the 13 kopia restore options, split into its own test
/// so its assert count doesn't compound the one above's.
#[test]
fn every_restore_option_lands_in_the_spec() {
    let wire = serde_json::to_value(build_restore(&full_request(), "media", at())).unwrap();
    let opts = &wire["spec"]["options"];
    assert_eq!(opts["enableFileDeletion"], true);
    assert_eq!(opts["ignorePermissionErrors"], false);
    assert_eq!(opts["writeFilesAtomically"], true);
    assert_eq!(opts["parallel"], 4);
    assert_eq!(opts["writeSparseFiles"], true);
    assert_eq!(opts["skipOwners"], true);
    assert_eq!(opts["skipPermissions"], false);
    assert_eq!(opts["skipTimes"], true);
    assert_eq!(opts["overwriteFiles"], false);
    assert_eq!(opts["overwriteDirectories"], false);
    assert_eq!(opts["overwriteSymlinks"], true);
    assert_eq!(opts["ignoreErrors"], false);
    assert_eq!(opts["skipExisting"], true);
}

#[test]
fn selection_note_names_a_partial_restore() {
    let mut restore = build_restore(&req(), "media", at());
    assert_eq!(selection_note(&restore), "");
    restore.spec.selection = Some(PathSelection {
        paths: vec!["docs/report.odt".into()],
    });
    assert_eq!(selection_note(&restore), " (partial: docs/report.odt)");
    restore.spec.selection = Some(PathSelection {
        paths: (1..=5).map(|i| format!("p{i}")).collect(),
    });
    assert_eq!(
        selection_note(&restore),
        " (partial: p1, p2, p3, and 2 more)"
    );
}

#[test]
fn minimal_restore_has_no_optional_noise_on_the_wire() {
    let wire = serde_json::to_value(build_restore(&req(), "media", at())).unwrap();
    assert_eq!(wire["metadata"]["name"], "restore-snap1-20260611030012");
    let spec = &wire["spec"];
    assert_eq!(spec["source"]["snapshotRef"]["name"], "snap1");
    assert_eq!(spec["target"]["pvcRef"]["name"], "data");
    for key in [
        "options",
        "selection",
        "policy",
        "failurePolicy",
        "repository",
        "mover",
        "credentialProjection",
    ] {
        assert!(spec.get(key).is_none(), "{key} should be absent");
    }
}

#[test]
fn identity_snapshot_id_lands_with_the_adr_capitalization() {
    let r = RestoreRequest {
        source: RestoreSource::Identity(IdentitySource {
            username: "u".into(),
            hostname: "h".into(),
            source_path: Some("/p".into()),
            snapshot_id: Some("abc123".into()),
            as_of: None,
            offset: None,
        }),
        repository: Some(RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: None,
        }),
        ..req()
    };
    let wire = serde_json::to_value(build_restore(&r, "media", at())).unwrap();
    assert_eq!(wire["spec"]["source"]["identity"]["snapshotID"], "abc123");
    assert_eq!(wire["spec"]["source"]["identity"]["username"], "u");
    assert_eq!(wire["spec"]["source"]["identity"]["sourcePath"], "/p");
}

fn with_phase(phase: &str) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r", "namespace": "media" },
        "spec": {
            "source": { "snapshotRef": { "name": "s" } },
            "target": { "pvcRef": { "name": "d" } }
        },
        "status": { "phase": phase }
    }))
    .unwrap()
}

#[test]
fn terminal_classification_is_exhaustive_and_correct() {
    for pending in ["Pending", "Resolving", "Restoring"] {
        assert!(terminal(&with_phase(pending)).is_none(), "{pending}");
    }
    assert!(matches!(terminal(&with_phase("Completed")), Some(Ok(_))));
    assert!(matches!(terminal(&with_phase("Failed")), Some(Err(_))));
}

/// A fanned-out populator (#443) with two claims: one restored, one
/// deploy-or-restore'd empty. Reused by the success and failure renderers.
fn two_claims(phase: &str, claims: serde_json::Value) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "app" },
        "spec": {
            "source": { "fromPolicy": { "name": "cfg" } },
            "target": { "populator": {} }
        },
        "status": { "phase": phase, "claims": claims }
    }))
    .unwrap()
}

/// Review wave 2, finding 8: this layer reads the PER-CLAIM records. With
/// several claims the top-level `resolved` is absent by design, so the old
/// renderer printed `kopia id ?`; now each claim's own id and target is listed.
#[test]
fn success_summary_lists_every_claims_own_id_and_target() {
    let restore = two_claims(
        "Completed",
        serde_json::json!({
            "data": {
                "phase": "Populated", "reason": "RestoreSucceeded",
                "resolved": { "resolution": "Snapshot", "kopiaSnapshotID": "abc123" }
            },
            "logs": {
                "phase": "Populated", "reason": "NoSnapshotContinue",
                "resolved": { "resolution": "NoSnapshot" }
            }
        }),
    );
    assert_eq!(
        success_summary(&restore),
        "restore app completed: 2 claims — pvc/data: kopia id abc123; \
             pvc/logs: empty volume (no snapshot)\n"
    );
    // One claim: still its OWN record, never `kopia id ?`.
    let one = two_claims(
        "Completed",
        serde_json::json!({
            "data": {
                "phase": "Populated", "reason": "RestoreSucceeded",
                "resolved": { "resolution": "Snapshot", "kopiaSnapshotID": "abc123" }
            }
        }),
    );
    assert_eq!(
        success_summary(&one),
        "restore app completed: 1 claim — pvc/data: kopia id abc123\n"
    );
}

/// Review wave 2, finding 8: a failed fan-out names WHICH claim failed, with
/// that claim's failure block and log tail; the healthy sibling is listed
/// without detail. One claim reads its own record directly.
#[test]
fn failure_detail_is_per_claim() {
    let restore = two_claims(
        "Failed",
        serde_json::json!({
            "data": {
                "phase": "Populated", "reason": "RestoreSucceeded",
                "message": "restored"
            },
            "logs": {
                "phase": "Failed", "reason": "MoverJobFailed",
                "message": "the populator restore mover Job `app-populate-deadbeef` failed",
                "failure": {
                    "kopiaErrorClass": "PermissionDenied",
                    "message": "kopia: cannot write /data",
                    "retryRecommended": false,
                    "stderrTail": "ERROR permission denied"
                },
                "logTail": "mover: restore failed"
            }
        }),
    );
    let text = failure_detail(&restore);
    assert_eq!(
        text,
        "restore app failed\n\
             claim data: Populated/RestoreSucceeded — restored\n\
             claim logs: Failed/MoverJobFailed — the populator restore mover Job \
             `app-populate-deadbeef` failed\n  \
             claim logs detail (PermissionDenied): kopia: cannot write /data\n\
             --- kopia stderr tail ---\nERROR permission denied\n\
             --- log tail ---\nmover: restore failed\n"
    );

    let one = two_claims(
        "Failed",
        serde_json::json!({
            "logs": {
                "phase": "Failed", "reason": "MoverJobFailed",
                "failure": {
                    "kopiaErrorClass": "PermissionDenied",
                    "message": "kopia: cannot write /data",
                    "retryRecommended": false
                },
                "logTail": "mover: restore failed"
            }
        }),
    );
    assert_eq!(
        failure_detail(&one),
        "restore app failed (claim logs) (PermissionDenied): kopia: cannot write /data\n\
             --- log tail ---\nmover: restore failed\n"
    );

    // A direct restore keeps reading the top-level fields.
    let direct: Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r" },
        "spec": {
            "source": { "snapshotRef": { "name": "s" } },
            "target": { "pvcRef": { "name": "d" } }
        },
        "status": {
            "phase": "Failed",
            "failure": { "kopiaErrorClass": "AuthFailure", "message": "bad password",
                         "retryRecommended": false },
            "logTail": "tail"
        }
    }))
    .unwrap();
    assert_eq!(
        failure_detail(&direct),
        "restore r failed (AuthFailure): bad password\n--- log tail ---\ntail\n"
    );
}

#[test]
fn success_summary_reports_id_bytes_files_and_target() {
    let restore: Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "r" },
        "spec": {
            "source": { "snapshotRef": { "name": "s" } },
            "target": { "pvcRef": { "name": "d" } }
        },
        "status": {
            "phase": "Completed",
            "resolved": { "kopiaSnapshotID": "abc123" },
            "progress": { "bytesRestored": 1536, "filesRestored": 12 },
            "target": { "pvcRef": { "name": "d" } }
        }
    }))
    .unwrap();
    assert_eq!(
        success_summary(&restore),
        "restore r completed: kopia id abc123, 1.5 KiB / 12 files into pvc/d\n"
    );
}
