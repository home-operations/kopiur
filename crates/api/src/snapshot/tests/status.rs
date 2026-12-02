use super::*;

#[test]
fn backup_status_roundtrips() {
    // Mirrors ADR-0001 §3.4 status block.
    let yaml = r#"
phase: Succeeded
origin: scheduled
snapshot:
  kopiaSnapshotID: k1f1ec0a8
  identity:
    username: postgres-data
    hostname: billing
    sourcePath: /data
timing:
  startTime: 2026-05-24T02:13:00Z
  endTime: 2026-05-24T02:18:42Z
  durationSeconds: 342
stats:
  sizeBytes: 4321098765
  bytesNew: 12345678
  filesNew: 1233
resolved:
  repository: { kind: Repository, name: nas-primary, namespace: backups }
  sources:
    - pvc: billing/postgres-data
      sourcePath: /data
logTail: "Snapshot created: k1f1ec0a8"
"#;
    let status: SnapshotStatus = from_yaml(yaml);
    assert_eq!(status.phase, Some(SnapshotPhase::Succeeded));
    assert_eq!(status.origin, Some(Origin::Scheduled));
    assert_eq!(
        status.snapshot.as_ref().unwrap().kopia_snapshot_id,
        "k1f1ec0a8"
    );
    assert_eq!(status.stats.as_ref().unwrap().size_bytes, Some(4321098765));

    let json = serde_json::to_value(&status).unwrap();
    let reparsed: SnapshotStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);
}

#[test]
fn backup_status_recorded_and_description_roundtrip() {
    use crate::recorded::{RecordedSnapshotMeta, RecordedSrc};
    let yaml = r#"
phase: Succeeded
snapshot:
  kopiaSnapshotID: k1
  identity:
    username: u
    hostname: h
    sourcePath: /data
  description: "pre-upgrade snapshot"
recorded:
  schema: 1
  src: inherited
  uid: 3001
  gid: 3001
  fsGroup: 65532
"#;
    let status: SnapshotStatus = from_yaml(yaml);
    assert_eq!(
        status.recorded,
        Some(RecordedSnapshotMeta {
            schema: 1,
            src: RecordedSrc::Inherited,
            uid: Some(3001),
            gid: Some(3001),
            fs_group: Some(65532),
        })
    );
    assert_eq!(
        status.snapshot.as_ref().unwrap().description.as_deref(),
        Some("pre-upgrade snapshot")
    );
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["recorded"]["fsGroup"], 65532, "camelCase wire key");
    let reparsed: SnapshotStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);

    // Absent stays absent — no null/{} noise on old rows.
    let bare: SnapshotStatus = from_yaml("phase: Succeeded\n");
    assert!(bare.recorded.is_none());
    let wire = serde_json::to_value(&bare).unwrap();
    assert!(wire.get("recorded").is_none());
}

#[test]
fn replicated_status_copied_from_roundtrips_and_absent_stays_absent() {
    use crate::common::RepositoryKind;
    // The lineage block a SnapshotReplication copy CR carries (migrate
    // cannot stamp kopia tags, so provenance lives on the CR status).
    let yaml = r#"
phase: Succeeded
origin: replicated
snapshot:
  kopiaSnapshotID: destid123
  identity:
    username: mydb
    hostname: prod
    sourcePath: /pvc/mydb
copiedFrom:
  repository: { kind: Repository, name: nas-primary, namespace: backups }
  sourceManifestId: srcid456
  startTime: 2026-08-01T02:00:00Z
"#;
    let status: SnapshotStatus = from_yaml(yaml);
    let cf = status.copied_from.as_ref().expect("copiedFrom decoded");
    assert_eq!(cf.repository.kind, RepositoryKind::Repository);
    assert_eq!(cf.repository.name, "nas-primary");
    assert_eq!(cf.source_manifest_id, "srcid456");
    assert_eq!(cf.start_time, "2026-08-01T02:00:00Z");

    // The exact camelCase wire keys — a drifting name is silently pruned
    // by the apiserver's structural schema.
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["copiedFrom"]["sourceManifestId"], "srcid456");
    assert_eq!(json["copiedFrom"]["startTime"], "2026-08-01T02:00:00Z");
    assert_eq!(json["copiedFrom"]["repository"]["name"], "nas-primary");
    let reparsed: SnapshotStatus = serde_json::from_value(json).unwrap();
    assert_eq!(status, reparsed);

    // Every other origin: absent stays absent (no null/{} noise).
    let bare: SnapshotStatus = from_yaml("phase: Succeeded\n");
    assert!(bare.copied_from.is_none());
    let wire = serde_json::to_value(&bare).unwrap();
    assert!(wire.get("copiedFrom").is_none());
}

#[test]
fn stored_recorded_with_future_src_decodes_gracefully() {
    // A newer operator wrote `src: workload` onto status; this version's
    // typed watcher must decode it (graceful-decode convention), not error.
    use crate::recorded::RecordedSrc;
    let status: SnapshotStatus = from_yaml("recorded:\n  schema: 1\n  src: workload\n  uid: 7\n");
    let rec = status.recorded.expect("decoded");
    assert_eq!(rec.src, RecordedSrc::Unknown);
    assert_eq!(rec.uid, Some(7));
}

fn stats(new: Option<i64>, modified: Option<i64>, unchanged: Option<i64>) -> SnapshotStats {
    crate::testutil::from_yaml(&format!(
        "{{filesNew: {}, filesModified: {}, filesUnchanged: {}}}",
        new.map_or("null".into(), |v| v.to_string()),
        modified.map_or("null".into(), |v| v.to_string()),
        unchanged.map_or("null".into(), |v| v.to_string()),
    ))
}

#[test]
fn total_files_unknown_is_absent() {
    // Nothing recorded ⇒ None (not a bogus 0).
    assert_eq!(stats(None, None, None).total_files(), None);
    // Any category present ⇒ Some, missing categories treated as 0.
    assert_eq!(stats(Some(3), None, None).total_files(), Some(3));
    assert_eq!(stats(Some(3), Some(1), Some(6)).total_files(), Some(10));
    // All-zero-but-present is a measured 0, not unknown.
    assert_eq!(stats(Some(0), Some(0), Some(0)).total_files(), Some(0));
}
