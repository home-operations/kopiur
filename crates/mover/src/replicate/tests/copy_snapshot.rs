//! Building the destination `Snapshot` CR for a copied manifest
//! (`copy_cr_name`, `build_copy_snapshot`, `copy_row_from_snapshot`) and the
//! repository ref mapping.

use super::*;

// --- copy_cr_name ------------------------------------------------------------

#[test]
fn copy_cr_name_is_deterministic_and_capped() {
    let a = copy_cr_name("offsite-mirror", "k1f1ec0a8deadbeefcafe0123456789ab");
    let b = copy_cr_name("offsite-mirror", "k1f1ec0a8deadbeefcafe0123456789ab");
    assert_eq!(a, b, "same inputs must mint the same name (SSA resume)");
    assert!(a.starts_with("offsite-mirror-copy-k1f1ec0a8deadbee"), "{a}");
    assert!(a.len() <= 63);

    // A very long replication name still yields a valid, deterministic name.
    let long = "r".repeat(80);
    let capped = copy_cr_name(&long, "k1f1ec0a8deadbeefcafe0123456789ab");
    assert!(capped.len() <= 63, "{} chars", capped.len());
    assert_eq!(
        capped,
        copy_cr_name(&long, "k1f1ec0a8deadbeefcafe0123456789ab")
    );
}

#[test]
fn copy_cr_names_differ_for_ids_sharing_a_16_char_prefix() {
    // The first-16 prefix collides; the trailing hash of the FULL id must
    // still keep the names distinct (the adoption-name lesson).
    let shared = "aaaaaaaaaaaaaaaa";
    let a = copy_cr_name("repl", &format!("{shared}111"));
    let b = copy_cr_name("repl", &format!("{shared}222"));
    assert_ne!(a, b);
}

// --- build_copy_snapshot -----------------------------------------------------

fn dest_repo() -> ReplicationRepositoryRef {
    ReplicationRepositoryRef {
        kind: "ClusterRepository".into(),
        name: "offsite".into(),
        namespace: None,
        uid: "dest-uid-1".into(),
        unique_id: None,
    }
}

fn source_repo() -> ReplicationSourceRef {
    ReplicationSourceRef {
        kind: "Repository".into(),
        name: "nas-primary".into(),
        namespace: Some("backups".into()),
    }
}

/// One canonical build shared by the per-facet tests below (kept apart so no
/// single test trips the cognitive-complexity ratchet).
fn built_copy() -> (kopiur_api::snapshot::Snapshot, SnapshotStatus) {
    let e = entry(
        "destid1",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    );
    build_copy_snapshot(
        "offsite-mirror",
        "backups",
        &dest_repo(),
        &source_repo(),
        &e,
        "srcid9",
        0,
    )
}

#[test]
fn build_copy_snapshot_metadata_and_labels() {
    let (snap, _) = built_copy();
    assert_eq!(
        snap.metadata.name.as_deref(),
        Some(copy_cr_name("offsite-mirror", "destid1").as_str())
    );
    assert_eq!(snap.metadata.namespace.as_deref(), Some("backups"));
    let labels = snap.metadata.labels.as_ref().expect("labels");
    assert_eq!(labels[ORIGIN_LABEL], "replicated");
    assert_eq!(labels[SNAPSHOT_ID_LABEL], "destid1");
    assert_eq!(labels[REPOSITORY_UID_LABEL], "dest-uid-1");
    assert_eq!(labels[SNAPSHOT_REPLICATION_LABEL], "offsite-mirror");
    assert_eq!(labels.len(), 4);
    // NO ownerReferences: deleting the SnapshotReplication never cascades.
    assert!(snap.metadata.owner_references.is_none());
}

#[test]
fn build_copy_snapshot_spec_pin_and_deletion_policy() {
    let (snap, _) = built_copy();
    let pin = snap.spec.repository.as_ref().expect("spec.repository pin");
    assert_eq!(pin.kind, RepositoryKind::ClusterRepository);
    assert_eq!(pin.name, "offsite");
    assert!(snap.spec.policy_ref.is_none());
    assert_eq!(snap.spec.deletion_policy, Some(DeletionPolicy::Delete));
    assert!(!snap.spec.pin);
}

#[test]
fn build_copy_snapshot_status_core() {
    let (_, status) = built_copy();
    assert_eq!(status.phase, Some(SnapshotPhase::Succeeded));
    assert_eq!(status.origin, Some(Origin::Replicated));
    let info = status.snapshot.as_ref().expect("status.snapshot");
    assert_eq!(info.kopia_snapshot_id, "destid1");
    assert_eq!(info.identity.username, "mydb");
    assert_eq!(info.identity.hostname, "prod");
    assert_eq!(info.identity.source_path.as_deref(), Some("/pvc/mydb"));
    let resolved = status.resolved.as_ref().expect("status.resolved");
    assert_eq!(resolved.repository.as_ref().unwrap().name, "offsite");
}

#[test]
fn build_copy_snapshot_lineage_and_timing() {
    let (_, status) = built_copy();
    let cf = status.copied_from.as_ref().expect("status.copiedFrom");
    assert_eq!(cf.repository.kind, RepositoryKind::Repository);
    assert_eq!(cf.repository.name, "nas-primary");
    assert_eq!(cf.repository.namespace.as_deref(), Some("backups"));
    assert_eq!(cf.source_manifest_id, "srcid9");
    assert_eq!(cf.start_time, "2026-08-01T02:00:00+00:00");
    let timing = status.timing.as_ref().expect("timing");
    assert_eq!(timing.duration_seconds, Some(300));
    assert_eq!(status.stats.as_ref().unwrap().size_bytes, Some(4096));
}

#[test]
fn build_copy_snapshot_truncates_a_foreign_description() {
    let mut e = entry(
        "destid2",
        "u",
        "h",
        "/p",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    );
    e.description = "☃".repeat(1000); // 3000 bytes of snowmen
    let (_, status) = build_copy_snapshot("r", "ns", &dest_repo(), &source_repo(), &e, "src", 0);
    let desc = status
        .snapshot
        .as_ref()
        .unwrap()
        .description
        .as_ref()
        .expect("description carried");
    assert!(desc.len() <= 1024);
    assert!(desc.chars().all(|c| c == '☃'), "char-boundary-safe cut");

    // Empty description is elided, not Some("").
    e.description = String::new();
    let (_, status) = build_copy_snapshot("r", "ns", &dest_repo(), &source_repo(), &e, "src", 0);
    assert!(status.snapshot.as_ref().unwrap().description.is_none());
}

// --- copy_row_from_snapshot --------------------------------------------------

#[test]
fn copy_row_extracts_identity_timing_and_pin() {
    let e = entry(
        "destid1",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    );
    let (mut snap, status) =
        build_copy_snapshot("r", "ns", &dest_repo(), &source_repo(), &e, "src", 0);
    snap.status = Some(status);
    let row = copy_row_from_snapshot(&snap).expect("row");
    assert_eq!(row.identity, t("mydb", "prod", "/pvc/mydb"));
    assert_eq!(row.start_time, Some(ts("2026-08-01T02:00:00Z")));
    assert_eq!(row.end_time, Some(ts("2026-08-01T02:05:00Z")));
    assert!(!row.pinned);

    // A row with no status (or no identity) is never prunable.
    snap.status = None;
    assert!(copy_row_from_snapshot(&snap).is_none());
}

// --- repository ref mapping --------------------------------------------------

#[test]
fn wire_repo_refs_map_kinds_via_the_serde_values() {
    let d = dest_repository_ref(&dest_repo());
    assert_eq!(d.kind, RepositoryKind::ClusterRepository);
    assert_eq!(d.name, "offsite");
    assert_eq!(d.namespace, None);
    let s = source_repository_ref(&source_repo());
    assert_eq!(s.kind, RepositoryKind::Repository);
    assert_eq!(s.namespace.as_deref(), Some("backups"));
}

// --- #887: a long replication name renders valid label values ----------------

#[test]
fn a_100_char_replication_name_stamps_a_valid_label_its_prune_selects() {
    let long = "r".repeat(100);
    let e = entry(
        "destid1",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    );
    let (snap, _) = build_copy_snapshot(
        &long,
        "backups",
        &dest_repo(),
        &source_repo(),
        &e,
        "srcid9",
        0,
    );
    let labels = snap.metadata.labels.as_ref().expect("labels");
    kopiur_testkit::assert_label_values_fit(labels);
    let stamped = &labels[SNAPSHOT_REPLICATION_LABEL];
    assert_eq!(*stamped, kopiur_api::naming::label_value(&long));
    // The prune LIST selects on exactly what the copy carries.
    let selector = super::super::prune_run::copy_rows_selector(&long, "dest-uid-1");
    assert!(
        selector.starts_with(&format!("{SNAPSHOT_REPLICATION_LABEL}={stamped},")),
        "{selector}"
    );
}
