use super::*;

#[test]
fn rows_and_produced_extraction_respect_labels_and_refs() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    use kopiur_api::snapshot::{ResolvedSnapshot, SnapshotInfo, SnapshotStatus};

    fn snap(
        name: &str,
        ns: &str,
        origin: &str,
        extra_labels: &[(&str, &str)],
        status: Option<SnapshotStatus>,
    ) -> Snapshot {
        let mut s = Snapshot::new(
            name,
            kopiur_api::snapshot::SnapshotSpec {
                repository: None,
                source: None,
                policy_ref: None,
                tags: None,
                failure_policy: None,
                deletion_policy: None,
                on_schedule_delete: None,
                pin: false,
                mover: None,
                description: None,
            },
        );
        let mut labels = BTreeMap::new();
        labels.insert(ORIGIN_LABEL.to_string(), origin.to_string());
        for (k, v) in extra_labels {
            labels.insert((*k).to_string(), (*v).to_string());
        }
        s.metadata.namespace = Some(ns.to_string());
        s.metadata.labels = Some(labels);
        s.status = status;
        s
    }

    let discovered = snap(
        "repo-disc-aaa",
        "ns1",
        "discovered",
        &[(REPOSITORY_UID_LABEL, "uid-1"), (SNAPSHOT_ID_LABEL, "aaa")],
        None,
    );
    let other_uid = snap(
        "other-disc-bbb",
        "ns1",
        "discovered",
        &[(REPOSITORY_UID_LABEL, "uid-2"), (SNAPSHOT_ID_LABEL, "bbb")],
        None,
    );
    let produced = snap(
        "nightly-1",
        "ns1",
        "scheduled",
        &[],
        Some(SnapshotStatus {
            snapshot: Some(SnapshotInfo {
                kopia_snapshot_id: "ccc".into(),
                identity: kopiur_api::common::ResolvedIdentity {
                    username: "u".into(),
                    hostname: "h".into(),
                    source_path: Some("/p".into()),
                },
                description: None,
            }),
            resolved: Some(ResolvedSnapshot {
                repository: Some(RepositoryRef {
                    kind: RepositoryKind::Repository,
                    name: "repo".into(),
                    namespace: None,
                }),
                sources: vec![],
                ..Default::default()
            }),
            ..Default::default()
        }),
    );

    let all = vec![discovered, other_uid, produced];
    let rows = rows_for(&direct(), "uid-1", &all);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].snapshot_id, "aaa");

    // A bare `kubectl create` manual Snapshot: NO origin label at all, no
    // status.origin — resolve_origin defaults it to Manual, so its id must
    // still be excluded from discovery (label-selector matching would miss it).
    let mut bare = snap(
        "manual-1",
        "ns1",
        "ignored",
        &[],
        Some(SnapshotStatus {
            snapshot: Some(SnapshotInfo {
                kopia_snapshot_id: "ddd".into(),
                identity: kopiur_api::common::ResolvedIdentity {
                    username: "u".into(),
                    hostname: "h".into(),
                    source_path: Some("/p".into()),
                },
                description: None,
            }),
            resolved: Some(ResolvedSnapshot {
                repository: Some(RepositoryRef {
                    kind: RepositoryKind::Repository,
                    name: "repo".into(),
                    namespace: None,
                }),
                sources: vec![],
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    bare.metadata.labels = None;

    let all = {
        let mut v = all;
        v.push(bare);
        v
    };
    // The produced snapshots resolve to Repository/repo in their own namespace.
    // Passing the repo uid the DISCOVERED rows carry is deliberate: the
    // origin filter must keep those rows out of the label arm.
    let ids = produced_ids_for(
        ScanOwner::Repository {
            name: "repo",
            namespace: "ns1",
        },
        "uid-1",
        &all,
    );
    assert_eq!(ids, ["ccc".to_string(), "ddd".to_string()].into());
    // …but not to a different Repository, nor to a ClusterRepository.
    assert!(
        produced_ids_for(
            ScanOwner::Repository {
                name: "repo",
                namespace: "other-ns",
            },
            "uid-1",
            &all,
        )
        .is_empty()
    );
    assert!(
        produced_ids_for(ScanOwner::ClusterRepository { name: "repo" }, "uid-1", &all).is_empty()
    );
}

#[test]
fn produced_ids_label_fallback_excludes_statusless_adopted_rows() {
    // A freshly-created adopted row (adoption inv. 4) has NO status yet —
    // its repository pin and kopia id arrive via a later status patch — but
    // it DOES carry the dedup labels from creation. The label arm must
    // contribute its id, or a scan in that window re-materializes a
    // discovered row for a just-adopted id (create/expire churn).
    fn labeled(name: &str, origin: &str, labels: &[(&str, &str)]) -> Snapshot {
        let mut s = Snapshot::new(
            name,
            serde_json::from_value::<kopiur_api::snapshot::SnapshotSpec>(serde_json::json!({}))
                .unwrap(),
        );
        let mut map = BTreeMap::new();
        map.insert(ORIGIN_LABEL.to_string(), origin.to_string());
        for (k, v) in labels {
            map.insert((*k).to_string(), (*v).to_string());
        }
        s.metadata.namespace = Some("apps".to_string());
        s.metadata.labels = Some(map);
        s
    }

    let owner = ScanOwner::Repository {
        name: "repo",
        namespace: "apps",
    };
    // Status-less adopted row of THIS repo → contributes via the label arm.
    let adopted = labeled(
        "pol-adopted-aaa",
        "adopted",
        &[(REPOSITORY_UID_LABEL, "uid-1"), (SNAPSHOT_ID_LABEL, "aaa")],
    );
    // Same shape but ANOTHER repository's uid → not ours, no contribution.
    let foreign_repo = labeled(
        "pol-adopted-bbb",
        "adopted",
        &[(REPOSITORY_UID_LABEL, "uid-2"), (SNAPSHOT_ID_LABEL, "bbb")],
    );
    // Discovered rows never count as produced, uid label or not.
    let discovered = labeled(
        "repo-disc-ccc",
        "discovered",
        &[(REPOSITORY_UID_LABEL, "uid-1"), (SNAPSHOT_ID_LABEL, "ccc")],
    );
    // Adopted-labeled but missing the snapshot-id label → nothing to contribute.
    let no_id = labeled(
        "pol-adopted-noid",
        "adopted",
        &[(REPOSITORY_UID_LABEL, "uid-1")],
    );
    let all = vec![adopted, foreign_repo, discovered, no_id];
    let ids = produced_ids_for(owner, "uid-1", &all);
    assert_eq!(
        ids,
        ["aaa".to_string()].into(),
        "only the status-less adopted row of THIS repo contributes"
    );
}

#[test]
fn reconcile_interval_honors_fast_refresh_but_caps_at_five_minutes() {
    // No catalog / slow refresh → the usual 5 minutes.
    assert_eq!(
        reconcile_interval(None),
        std::time::Duration::from_secs(300)
    );
    let slow: CatalogBounds = serde_json::from_value(
        serde_json::json!({ "periodicRefresh": true, "refreshInterval": "2h" }),
    )
    .unwrap();
    assert_eq!(
        reconcile_interval(Some(&slow)),
        std::time::Duration::from_secs(300)
    );
    // A faster refresh (with periodic ON) shortens the requeue so the cadence fires.
    let fast: CatalogBounds = serde_json::from_value(
        serde_json::json!({ "periodicRefresh": true, "refreshInterval": "30s" }),
    )
    .unwrap();
    assert_eq!(
        reconcile_interval(Some(&fast)),
        std::time::Duration::from_secs(30)
    );
    // Periodic refresh OFF (default): the interval is inert — stay at 5 minutes
    // even with a fast `refreshInterval` set.
    let fast_off: CatalogBounds =
        serde_json::from_value(serde_json::json!({ "refreshInterval": "30s" })).unwrap();
    assert_eq!(
        reconcile_interval(Some(&fast_off)),
        std::time::Duration::from_secs(300)
    );
}

#[test]
fn identity_key_is_user_at_host_colon_path() {
    let src = SnapshotSource {
        user_name: "legacy".into(),
        host: "media".into(),
        path: "/data".into(),
    };
    assert_eq!(identity_key(&src), "legacy@media:/data");
}
