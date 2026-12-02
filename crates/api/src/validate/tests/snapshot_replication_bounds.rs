use super::*;
use crate::error::ReplicationError;

#[test]
fn srepl_empty_matcher_is_rejected_in_both_lists_with_indexed_paths() {
    use crate::snapshot_replication::{IdentityMatcher, IdentitySelection, SelectionSpec};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![
                IdentityMatcher {
                    username: Some("pg-*".into()),
                    hostname: None,
                    source_path: None,
                },
                IdentityMatcher::default(), // empty → rejected, include[1]
            ],
            exclude: vec![IdentityMatcher::default()], // empty → rejected, exclude[0]
        }),
        latest_only: false,
    });
    let errs = validate_snapshot_replication(&spec);
    let fields: Vec<&str> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::Replication(ReplicationError::EmptyIdentityMatcher { field }) => {
                Some(field.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "SnapshotReplication spec.selection.identities.include[1]",
            "SnapshotReplication spec.selection.identities.exclude[0]",
        ],
        "got {errs:?}"
    );
}

#[test]
fn srepl_bad_glob_component_is_rejected_per_component() {
    use crate::snapshot_replication::{IdentityMatcher, IdentitySelection, SelectionSpec};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.selection = Some(SelectionSpec {
        identities: Some(IdentitySelection {
            include: vec![IdentityMatcher {
                username: Some("data[0-9]".into()), // unsupported character class
                hostname: Some("ok-*".into()),
                source_path: Some("".into()), // empty pattern
            }],
            exclude: vec![],
        }),
        latest_only: false,
    });
    let errs = validate_snapshot_replication(&spec);
    let fields: Vec<&str> = errs
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "SnapshotReplication spec.selection.identities.include[0].username",
            "SnapshotReplication spec.selection.identities.include[0].sourcePath",
        ],
        "each bad component flagged, the good one not: {errs:?}"
    );
}

#[test]
fn srepl_migrate_parallel_zero_is_rejected() {
    use crate::snapshot_replication::MigrateOptions;
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.migrate = Some(MigrateOptions {
        parallel: Some(0),
        ..Default::default()
    });
    let errs = validate_snapshot_replication(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::InvalidFieldValue { field, .. }
                if field == "SnapshotReplication spec.migrate.parallel"
        )),
        "{errs:?}"
    );
    // >= 1 passes.
    spec.migrate = Some(MigrateOptions {
        parallel: Some(1),
        ..Default::default()
    });
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_migrate_throttle_rejects_non_positive_rates_per_side() {
    use crate::common::{MigrateThrottle, Throttle};
    use crate::snapshot_replication::MigrateOptions;
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    // A zero on one side and a negative on the other: BOTH must be reported, and
    // each message must name the side + the knob (a per-side cap is useless
    // guidance if the operator can't tell which connection is wrong).
    spec.migrate = Some(MigrateOptions {
        throttle: Some(MigrateThrottle {
            source: Some(Throttle {
                download_bytes_per_second: Some(0),
                ..Default::default()
            }),
            destination: Some(Throttle {
                upload_bytes_per_second: Some(-1),
                write_ops_per_second: Some(0),
                ..Default::default()
            }),
        }),
        ..Default::default()
    });
    let fields: Vec<String> = validate_snapshot_replication(&spec)
        .iter()
        .filter_map(|e| match e {
            ValidationError::InvalidFieldValue { field, .. } => Some(field.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            "SnapshotReplication spec.migrate.throttle.source.downloadBytesPerSecond",
            "SnapshotReplication spec.migrate.throttle.destination.uploadBytesPerSecond",
            "SnapshotReplication spec.migrate.throttle.destination.writeOpsPerSecond",
        ],
        "every offending knob is named, source side first"
    );

    // 1 is the smallest accepted rate; unset knobs are always fine.
    spec.migrate = Some(MigrateOptions {
        throttle: Some(MigrateThrottle {
            source: Some(Throttle {
                download_bytes_per_second: Some(1),
                ..Default::default()
            }),
            destination: Some(Throttle {
                upload_bytes_per_second: Some(1),
                read_ops_per_second: Some(1),
                write_ops_per_second: Some(1),
                ..Default::default()
            }),
        }),
        ..Default::default()
    });
    assert!(validate_snapshot_replication(&spec).is_empty());

    // An empty MigrateThrottle constrains nothing and is accepted (both sides
    // simply inherit their repository's moverDefaults).
    spec.migrate = Some(MigrateOptions {
        throttle: Some(MigrateThrottle::default()),
        ..Default::default()
    });
    assert!(validate_snapshot_replication(&spec).is_empty());
}

#[test]
fn srepl_migrate_throttle_roundtrips_camel_case_through_the_apiserver_path() {
    // YAML → JSON → typed, the way the cluster parses it.
    use crate::snapshot_replication::SnapshotReplicationSpec;
    use crate::testutil::from_yaml;
    let spec: SnapshotReplicationSpec = from_yaml(
        r#"
sourceRef: { name: nas-primary }
destinationRef: { name: offsite }
schedule: { cron: "0 6 * * *" }
migrate:
  parallel: 2
  throttle:
    source:
      downloadBytesPerSecond: 20971520
      readOpsPerSecond: 200
    destination:
      uploadBytesPerSecond: 5242880
      writeOpsPerSecond: 50
"#,
    );
    let t = spec
        .migrate
        .as_ref()
        .and_then(|m| m.throttle.as_ref())
        .expect("migrate.throttle set");
    let src = t.source.as_ref().expect("source side set");
    assert_eq!(src.download_bytes_per_second, Some(20 * 1024 * 1024));
    assert_eq!(src.read_ops_per_second, Some(200));
    assert_eq!(src.upload_bytes_per_second, None);
    let dst = t.destination.as_ref().expect("destination side set");
    assert_eq!(dst.upload_bytes_per_second, Some(5 * 1024 * 1024));
    assert_eq!(dst.write_ops_per_second, Some(50));

    // Re-serializing keeps the camelCase wire shape and elides unset knobs.
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(
        json["migrate"]["throttle"]["source"]["readOpsPerSecond"],
        200
    );
    assert!(
        json["migrate"]["throttle"]["source"]
            .get("uploadBytesPerSecond")
            .is_none(),
        "unset knobs are elided: {json}"
    );
    let reparsed: SnapshotReplicationSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn srepl_retention_that_keeps_nothing_is_rejected() {
    use crate::snapshot_replication::{MirrorSourcePruning, NoPruning, Pruning};
    let mut spec = srepl_spec(
        srepl_ref(RepositoryKind::Repository, "a", None),
        srepl_ref(RepositoryKind::Repository, "b", None),
        "0 6 * * *",
    );
    spec.pruning = Some(Pruning::Retention(Retention::default()));
    let errs = validate_snapshot_replication(&spec);
    assert_eq!(
        errs,
        vec![ReplicationError::RetentionKeepsNothing.into()],
        "an all-absent retention keeps nothing"
    );

    // Any keep* bucket satisfies it.
    spec.pruning = Some(Pruning::Retention(Retention {
        keep_annual: Some(1),
        ..Default::default()
    }));
    assert!(validate_snapshot_replication(&spec).is_empty());

    // The marker modes carry no retention and are always fine.
    spec.pruning = Some(Pruning::None(NoPruning {}));
    assert!(validate_snapshot_replication(&spec).is_empty());
    spec.pruning = Some(Pruning::MirrorSource(MirrorSourcePruning {}));
    assert!(validate_snapshot_replication(&spec).is_empty());
}

/// The same rejections, through the REAL wire shape users apply: YAML → JSON →
/// typed, then the aggregate validator (mirrors the RepositoryReplication
/// entry-point test above).
#[test]
fn srepl_yaml_entry_point_rejects_and_accepts() {
    let bad: SnapshotReplicationSpec = crate::testutil::from_yaml(
        r#"
sourceRef: { name: nas-primary }
destinationRef: { name: nas-primary }
schedule: { cron: "0 6 * * *" }
pruning: { retention: {} }
"#,
    );
    let errs = validate_snapshot_replication(&bad);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Replication(ReplicationError::SnapshotReplicationSelfTarget { .. })
        )),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Replication(ReplicationError::RetentionKeepsNothing)
        )),
        "{errs:?}"
    );

    let ok: SnapshotReplicationSpec = crate::testutil::from_yaml(
        r#"
sourceRef: { name: nas-primary }
destinationRef: { kind: ClusterRepository, name: offsite }
schedule: { cron: "0 6 * * *", jitter: 30m }
selection:
  identities:
    include:
      - username: pg-*
  latestOnly: true
migrate: { parallel: 2, policies: none }
pruning: { mirrorSource: {} }
"#,
    );
    assert!(validate_snapshot_replication(&ok).is_empty());
}
