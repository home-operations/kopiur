use super::*;

#[test]
fn storage_stats_index_blob_count_roundtrips() {
    let stats = StorageStats {
        snapshot_count: Some(12),
        total_size: None,
        total_size_bytes: Some(442_000_000),
        last_observed_at: None,
        index_blob_count: Some(1448),
        index_blob_count_at: Some("2026-06-01T03:00:00Z".into()),
    };
    let json = serde_json::to_value(&stats).unwrap();
    assert_eq!(json["indexBlobCount"], 1448);
    assert_eq!(json["indexBlobCountAt"], "2026-06-01T03:00:00Z");
    assert_eq!(json["totalSizeBytes"], 442_000_000_i64);
    let back: StorageStats = serde_json::from_value(json).unwrap();
    assert_eq!(back, stats);
}

/// #458: the count's own timestamp, parsed the cluster's way. It must be
/// separate from `lastObservedAt` (the catalog scan's), because the two have
/// different writers and the reconciler compares only this one against a
/// post-maintenance recount. A pre-upgrade status carrying a count and NO
/// stamp must still decode.
#[test]
fn storage_stats_index_blob_count_at_is_distinct_and_optional() {
    let stats: StorageStats = from_yaml(
        "snapshotCount: 3\nlastObservedAt: 2026-06-01T00:00:00Z\n\
             indexBlobCount: 4200\nindexBlobCountAt: 2026-06-02T09:30:00Z\n",
    );
    assert_eq!(stats.index_blob_count, Some(4200));
    assert_eq!(
        stats.index_blob_count_at.as_deref(),
        Some("2026-06-02T09:30:00Z")
    );
    assert_eq!(
        stats.last_observed_at.as_deref(),
        Some("2026-06-01T00:00:00Z")
    );

    let legacy: StorageStats = from_yaml("indexBlobCount: 4200\n");
    assert_eq!(legacy.index_blob_count, Some(4200));
    assert!(legacy.index_blob_count_at.is_none());
    assert!(
        serde_json::to_value(&legacy)
            .unwrap()
            .get("indexBlobCountAt")
            .is_none(),
        "an absent stamp must stay elided"
    );
}

#[test]
fn catalog_status_foreign_snapshot_count_roundtrips() {
    let status: CatalogStatus = from_yaml(
        "discoveredBackupCount: 42\nlastRefreshAt: 2026-06-01T00:00:00Z\nforeignSnapshotCount: 7\n",
    );
    assert_eq!(status.foreign_snapshot_count, Some(7));
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["foreignSnapshotCount"], 7);
    let back: CatalogStatus = serde_json::from_value(json).unwrap();
    assert_eq!(back, status);

    // Absent stays None and is elided (no stored-object churn).
    let bare: CatalogStatus = from_yaml("{}\n");
    assert!(bare.foreign_snapshot_count.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("foreignSnapshotCount")
            .is_none(),
        "absent foreignSnapshotCount must be elided"
    );
}

#[test]
fn catalog_status_coverage_roundtrips_and_tolerates_unknown() {
    use crate::common::PhaseLabel;
    let status: CatalogStatus = from_yaml("coverage: Capped\n");
    assert_eq!(status.coverage, Some(CatalogCoverage::Capped));
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["coverage"], "Capped");
    assert_eq!(
        serde_json::from_value::<CatalogStatus>(json).unwrap(),
        status
    );

    // A value from a newer operator decodes instead of poisoning the watch.
    let newer: CatalogStatus = from_yaml("coverage: Sampled\n");
    assert_eq!(
        newer.coverage,
        Some(CatalogCoverage::Unknown("Sampled".into()))
    );
    assert_eq!(serde_json::to_value(&newer).unwrap()["coverage"], "Sampled");

    assert_eq!(
        CatalogCoverage::canonical(),
        vec!["Complete", "Capped", "Partial"]
    );
    let bare: CatalogStatus = from_yaml("{}\n");
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("coverage")
            .is_none()
    );
}

#[test]
fn catalog_status_scan_request_honored_roundtrips() {
    let status: CatalogStatus = from_yaml(
        "lastRefreshAt: 2026-06-01T00:00:00Z\nscanRequestHonored: 2026-06-01T00:00:00Z\n",
    );
    assert_eq!(
        status.scan_request_honored.as_deref(),
        Some("2026-06-01T00:00:00Z")
    );
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["scanRequestHonored"], "2026-06-01T00:00:00Z");
    let back: CatalogStatus = serde_json::from_value(json).unwrap();
    assert_eq!(back, status);

    // Absent stays None and is elided.
    let bare: CatalogStatus = from_yaml("{}\n");
    assert!(bare.scan_request_honored.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("scanRequestHonored")
            .is_none(),
        "absent scanRequestHonored must be elided"
    );
}

#[test]
fn catalog_status_scan_request_attempt_at_roundtrips() {
    let status: CatalogStatus = from_yaml(
        "lastRefreshAt: 2026-06-01T00:00:00Z\nscanRequestAttemptAt: 2026-06-01T00:05:00Z\n",
    );
    assert_eq!(
        status.scan_request_attempt_at.as_deref(),
        Some("2026-06-01T00:05:00Z")
    );
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["scanRequestAttemptAt"], "2026-06-01T00:05:00Z");
    let back: CatalogStatus = serde_json::from_value(json).unwrap();
    assert_eq!(back, status);

    // Absent stays None and is elided.
    let bare: CatalogStatus = from_yaml("{}\n");
    assert!(bare.scan_request_attempt_at.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("scanRequestAttemptAt")
            .is_none(),
        "absent scanRequestAttemptAt must be elided"
    );
}

#[test]
fn catalog_foreign_snapshots_round_trips_on_repository() {
    use crate::common::ForeignSnapshots;

    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             catalog:\n  foreignSnapshots: Fallback\n",
    );
    assert_eq!(
        spec.catalog.as_ref().and_then(|c| c.foreign_snapshots),
        Some(ForeignSnapshots::Fallback)
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["catalog"]["foreignSnapshots"], "Fallback");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             catalog:\n  foreignSnapshots: Ignore\n",
    );
    assert_eq!(
        spec.catalog.as_ref().and_then(|c| c.foreign_snapshots),
        Some(ForeignSnapshots::Ignore)
    );

    // Absent stays None and is elided.
    let bare: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             catalog: {}\n",
    );
    assert!(bare.catalog.as_ref().unwrap().foreign_snapshots.is_none());
    assert!(
        serde_json::to_value(&bare).unwrap()["catalog"]
            .get("foreignSnapshots")
            .is_none(),
        "absent catalog.foreignSnapshots must be elided"
    );
}

#[test]
fn catalog_adoption_round_trips_on_repository() {
    use crate::common::SnapshotAdoption;

    let spec: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             catalog:\n  adoption: Ignore\n",
    );
    assert_eq!(
        spec.catalog.as_ref().and_then(|c| c.adoption),
        Some(SnapshotAdoption::Ignore)
    );
    let json = serde_json::to_value(&spec).expect("serialize");
    assert_eq!(json["catalog"]["adoption"], "Ignore");
    let reparsed: RepositorySpec = serde_json::from_value(json).expect("reparse");
    assert_eq!(spec, reparsed);

    // Absent stays None and is elided; no schema default (context-dependent).
    let bare: RepositorySpec = from_yaml(
        "backend: { filesystem: { path: /repo } }\n\
             encryption: { passwordSecretRef: { name: s } }\n\
             catalog: {}\n",
    );
    assert!(bare.catalog.as_ref().unwrap().adoption.is_none());
    assert!(
        serde_json::to_value(&bare).unwrap()["catalog"]
            .get("adoption")
            .is_none(),
        "absent catalog.adoption must be elided"
    );

    let crd = Repository::crd();
    let crd_json = serde_json::to_value(&crd).unwrap();
    let prop = &crd_json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["properties"]["catalog"]["properties"]["adoption"];
    assert!(
        prop.get("default").is_none(),
        "catalog.adoption must NOT carry a schema default: {prop}"
    );
}
