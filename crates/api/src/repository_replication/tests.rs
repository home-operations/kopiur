use super::*;
use crate::common::RepositoryKind;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

#[test]
fn repository_replication_crd_metadata_is_correct() {
    let crd = RepositoryReplication::crd();
    assert_eq!(crd.spec.group, "kopiur.home-operations.com");
    assert_eq!(crd.spec.names.kind, "RepositoryReplication");
    assert_eq!(crd.spec.names.plural, "repositoryreplications");
    assert_eq!(crd.spec.scope, "Namespaced");
    assert_eq!(crd.spec.versions[0].name, "v1alpha1");
}

#[test]
fn repository_replication_roundtrip() {
    // sourceRef + destination (externally-tagged backend) + schedule.
    let yaml = r#"
sourceRef:
  kind: Repository
  name: nas-primary
destination:
  s3:
    bucket: offsite-mirror
    region: us-east-1
    auth:
      secretRef:
        name: offsite-creds
schedule:
  cron: "0 5 * * *"
  jitter: 1h
suspend: false
"#;
    let spec: RepositoryReplicationSpec = from_yaml(yaml);
    assert_eq!(spec.source_ref.kind, RepositoryKind::Repository);
    assert_eq!(spec.source_ref.name, "nas-primary");
    // Destination is exactly one backend variant (the type guarantees it).
    match &spec.destination {
        DirectBackend::S3(s3) => assert_eq!(s3.bucket, "offsite-mirror"),
        other => panic!("expected S3 destination, got {}", other.kind_str()),
    }
    assert_eq!(spec.schedule.cron, "0 5 * * *");
    assert_eq!(spec.schedule.jitter.as_deref(), Some("1h"));
    assert!(!spec.suspend);

    let json = serde_json::to_value(&spec).expect("serialize");
    // Externally tagged destination backend.
    assert_eq!(json["destination"]["s3"]["bucket"], "offsite-mirror");
    let reparsed: RepositoryReplicationSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn minimal_true_mirror_spec_omits_optionals() {
    // A true mirror reuses the source password (sync-to is a blob copy), so there
    // is no destination-encryption knob to set.
    let yaml = r#"
sourceRef: { name: nas-primary }
destination: { filesystem: { path: /mirror } }
schedule: { cron: "0 6 * * 0" }
"#;
    let spec: RepositoryReplicationSpec = from_yaml(yaml);
    // sourceRef.kind defaults to Repository.
    assert_eq!(spec.source_ref.kind, RepositoryKind::Repository);
    let json = serde_json::to_value(&spec).unwrap();
    assert!(json.get("suspend").is_none());
    // #216: no `sync` block set → the field is entirely absent on the wire,
    // reproducing today's argv exactly (no dormant defaults sneak in).
    assert!(spec.sync.is_none());
    assert!(json.get("sync").is_none());
}

#[test]
fn sync_options_roundtrip_full_block() {
    // #216: every `spec.sync` tuning knob round-trips through the cluster's
    // YAML → serde_json::Value → typed path.
    let yaml = r#"
sourceRef: { name: nas-primary }
destination: { filesystem: { path: /mirror } }
schedule: { cron: "0 5 * * *" }
sync:
  parallel: 8
  deleteExtra: true
  mustExist: false
  times: true
  update: false
  maxDownloadSpeedBytesPerSecond: 1000000
  maxUploadSpeedBytesPerSecond: 500000
"#;
    let spec: RepositoryReplicationSpec = from_yaml(yaml);
    let sync = spec.sync.expect("sync block set");
    assert_eq!(sync.parallel, Some(8));
    assert!(sync.delete_extra);
    assert_eq!(sync.must_exist, Some(false));
    assert_eq!(sync.times, Some(true));
    assert_eq!(sync.update, Some(false));
    assert_eq!(sync.max_download_speed_bytes_per_second, Some(1_000_000));
    assert_eq!(sync.max_upload_speed_bytes_per_second, Some(500_000));

    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["sync"]["parallel"], 8);
    assert_eq!(json["sync"]["deleteExtra"], true);
    assert_eq!(json["sync"]["mustExist"], false);
    let reparsed: RepositoryReplicationSpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);
}

#[test]
fn sync_options_omits_unset_leaf_fields() {
    // A `sync` block that only sets `parallel` must not serialize the other
    // (unset) knobs — `deleteExtra`'s `false` default also skips (Not::not).
    let yaml = r#"
sourceRef: { name: nas-primary }
destination: { filesystem: { path: /mirror } }
schedule: { cron: "0 5 * * *" }
sync:
  parallel: 4
"#;
    let spec: RepositoryReplicationSpec = from_yaml(yaml);
    let json = serde_json::to_value(&spec).unwrap();
    let sync_json = &json["sync"];
    assert_eq!(sync_json["parallel"], 4);
    assert!(sync_json.get("deleteExtra").is_none());
    assert!(sync_json.get("mustExist").is_none());
    assert!(sync_json.get("times").is_none());
    assert!(sync_json.get("update").is_none());
    assert!(sync_json.get("maxDownloadSpeedBytesPerSecond").is_none());
    assert!(sync_json.get("maxUploadSpeedBytesPerSecond").is_none());
}

#[test]
fn stored_cr_with_removed_destination_encryption_still_deserializes() {
    // The field was removed (sync-to is a blob copy; it never did anything). A CR
    // stored while the field existed must still round-trip: serde silently drops
    // the now-unknown key (no `deny_unknown_fields`), so existing objects keep
    // reconciling instead of failing to decode.
    let yaml = r#"
sourceRef: { name: nas-primary }
destination: { filesystem: { path: /mirror } }
destinationEncryption:
  passwordSecretRef: { name: legacy-creds, key: KOPIA_PASSWORD }
schedule: { cron: "0 6 * * 0" }
"#;
    let spec: RepositoryReplicationSpec = from_yaml(yaml);
    assert_eq!(spec.source_ref.name, "nas-primary");
    assert_eq!(spec.schedule.cron, "0 6 * * 0");
}

#[test]
fn replication_phase_all_covers_every_variant() {
    use crate::common::PhaseLabel;
    let labels: Vec<&str> = RepositoryReplicationPhase::ALL
        .iter()
        .map(|p| p.label())
        .collect();
    assert_eq!(RepositoryReplicationPhase::ALL.len(), 5);
    assert!(labels.iter().all(|l| !l.is_empty()));
}

#[test]
fn status_roundtrips() {
    let status: RepositoryReplicationStatus = from_yaml(
        "phase: Succeeded\ndestinationBackend: s3\nlastReplicated: 2026-06-09T05:00:00Z\nlastReplicatedBytes: 12345\n",
    );
    assert_eq!(status.phase, Some(RepositoryReplicationPhase::Succeeded));
    assert_eq!(status.destination_backend.as_deref(), Some("s3"));
    assert_eq!(status.last_replicated_bytes, Some(12345));
    let json = serde_json::to_value(&status).unwrap();
    let reparsed: RepositoryReplicationStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);
}

#[test]
fn manual_run_status_roundtrips_the_apiserver_way() {
    use crate::common::ReplicationManualRunPhase;
    // Parsed the cluster's way (YAML -> serde_json::Value -> typed), which
    // is the only path that proves the camelCase wire names land.
    let status: RepositoryReplicationStatus = from_yaml(
        "phase: Succeeded\nmanualRun:\n  requestedAt: 2026-06-11T12:00:00Z\n  phase: Succeeded\n  completedAt: 2026-06-11T12:01:42Z\n",
    );
    let manual = status.manual_run.as_ref().expect("manualRun decodes");
    assert_eq!(manual.requested_at.as_deref(), Some("2026-06-11T12:00:00Z"));
    assert_eq!(manual.phase, Some(ReplicationManualRunPhase::Succeeded));
    assert_eq!(manual.completed_at.as_deref(), Some("2026-06-11T12:01:42Z"));
    assert!(manual.answers("2026-06-11T12:00:00Z"));
    let reparsed: RepositoryReplicationStatus =
        serde_json::from_value(serde_json::to_value(&status).unwrap()).unwrap();
    assert_eq!(status, reparsed);

    // A manualRun phase written by a NEWER operator decodes instead of
    // poisoning the typed watch for every RepositoryReplication.
    let skewed: RepositoryReplicationStatus =
        from_yaml("manualRun:\n  requestedAt: 2026-06-11T12:00:00Z\n  phase: Queued\n");
    assert_eq!(
        skewed.manual_run.and_then(|m| m.phase),
        Some(ReplicationManualRunPhase::Unknown("Queued".into()))
    );
}

#[test]
fn manual_run_is_absent_from_a_status_that_never_requested_one() {
    let status: RepositoryReplicationStatus = from_yaml("phase: Succeeded\n");
    assert!(status.manual_run.is_none());
    // …and never serializes as an explicit null.
    let json = serde_json::to_value(&status).unwrap();
    assert!(json.get("manualRun").is_none(), "{json}");
}

/// A kopia server owns its storage, so blobs are never copied to one.
#[test]
fn the_destination_schema_has_no_kopia_server() {
    let crd = serde_json::to_value(RepositoryReplication::crd()).unwrap();
    let destination = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["properties"]["destination"]["properties"];
    let mut keys: Vec<_> = destination.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "azure",
            "b2",
            "filesystem",
            "gcs",
            "gdrive",
            "rclone",
            "s3",
            "sftp",
            "webDav"
        ]
    );
}
