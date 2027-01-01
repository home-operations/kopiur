use super::*;
use kopiur_api::testutil::from_yaml;
use kopiur_ui_model::views::ReplicationPhaseView;

#[test]
fn a_repository_replication_row_names_its_backend_and_last_run() {
    let r: RepositoryReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: RepositoryReplication
metadata: { name: blobsync, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destination: { s3: { bucket: dr-bucket } }
  schedule: { cron: "0 5 * * *" }
status:
  phase: Succeeded
  destinationBackend: S3
  lastReplicated: "2026-09-08T05:12:00Z"
  nextScheduledAt: "2026-09-09T05:00:00Z"
  lastReplicatedBytes: 1048576
  lastReplicatedBlobs: 42
"#,
    );
    let row = repository_replication_row(&r);
    assert_eq!(row.namespace, "media");
    assert_eq!(row.name, "blobsync");
    assert_eq!(row.source, "Repository/media/nas");
    assert_eq!(row.destination_backend.as_deref(), Some("S3"));
    assert_eq!(row.cron, "0 5 * * *");
    assert!(!row.suspended);
    assert_eq!(row.phase, Some(ReplicationPhaseView::Succeeded));
    assert_eq!(row.last_replicated_bytes, Some(1_048_576));
    assert_eq!(row.last_replicated_blobs, Some(42));
}

#[test]
fn an_unreconciled_repository_replication_reads_its_backend_from_the_spec() {
    let r: RepositoryReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: RepositoryReplication
metadata: { name: fresh, namespace: media }
spec:
  sourceRef: { kind: ClusterRepository, name: shared }
  destination: { filesystem: { path: /mirror } }
  schedule: { cron: "0 5 * * *" }
  suspend: true
"#,
    );
    let row = repository_replication_row(&r);
    assert_eq!(row.source, "ClusterRepository/shared");
    assert_eq!(row.destination_backend.as_deref(), Some("Filesystem"));
    assert!(row.suspended);
    assert_eq!(row.phase, None);
}

#[test]
fn a_replication_row_is_dated_by_when_it_failed_not_its_last_success() {
    let r: RepositoryReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: RepositoryReplication
metadata: { name: blobsync, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destination: { s3: { bucket: dr-bucket } }
  schedule: { cron: "0 5 * * *" }
status:
  phase: Failed
  lastReplicated: "2026-09-01T05:12:00Z"
  conditions:
    - { type: Ready, status: "False", reason: Failed, message: broke, lastTransitionTime: "2026-09-08T04:00:00Z" }
"#,
    );
    assert_eq!(
        repository_replication_row(&r).failing_since.as_deref(),
        Some("2026-09-08T04:00:00+00:00")
    );
    let s: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: offsite, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destinationRef: { kind: ClusterRepository, name: shared }
  schedule: { cron: "0 3 * * *" }
status:
  phase: Failed
  lastReplicated: "2026-09-01T03:10:00Z"
  conditions:
    - { type: Ready, status: "False", reason: Failed, message: broke, lastTransitionTime: "2026-09-08T04:00:00Z" }
"#,
    );
    assert_eq!(
        snapshot_replication_row(&s).failing_since.as_deref(),
        Some("2026-09-08T04:00:00+00:00")
    );
}

#[test]
fn a_snapshot_replication_row_carries_its_last_runs_counters() {
    let r: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: offsite, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destinationRef: { kind: ClusterRepository, name: shared }
  schedule: { cron: "0 3 * * *" }
status:
  phase: Replicating
  lastReplicated: "2026-09-08T03:10:00Z"
  lastRun:
    identitiesSelected: 3
    snapshotsCopied: 7
    alreadyPresent: 120
    failed: 1
    pruned: 2
    staleCopiesRemoved: 4
    damagedCopies: 5
"#,
    );
    let row = snapshot_replication_row(&r);
    assert_eq!(row.source, "Repository/media/nas");
    assert_eq!(row.destination, "ClusterRepository/shared");
    assert_eq!(row.phase, Some(ReplicationPhaseView::Replicating));
    assert_eq!(row.identities_selected, Some(3));
    assert_eq!(row.snapshots_copied, Some(7));
    assert_eq!(row.already_present, Some(120));
    assert_eq!(row.failed, Some(1));
    assert_eq!(row.pruned, Some(2));
    assert_eq!(row.stale_copies_removed, Some(4));
    assert_eq!(row.damaged_copies, Some(5));
}

#[test]
fn a_replication_phase_from_a_newer_operator_degrades_to_a_labelled_chip() {
    let r: SnapshotReplication = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotReplication
metadata: { name: odd, namespace: media }
spec:
  sourceRef: { kind: Repository, name: nas }
  destinationRef: { kind: ClusterRepository, name: shared }
  schedule: { cron: "0 3 * * *" }
status: { phase: Reconciling }
"#,
    );
    assert_eq!(
        snapshot_replication_row(&r).phase,
        Some(ReplicationPhaseView::Unknown {
            raw: "Reconciling".into()
        })
    );
}

#[test]
fn the_envelope_keys_are_the_two_kinds() {
    let body = serde_json::to_value(ReplicationsView {
        repository: Vec::new(),
        snapshot: Vec::new(),
    })
    .unwrap();
    assert!(body.get("repository").is_some(), "got {body}");
    assert!(body.get("snapshot").is_some(), "got {body}");
}
