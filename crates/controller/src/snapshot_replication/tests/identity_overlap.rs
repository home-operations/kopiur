use super::*;

// --- identity-overlap verdict ---------------------------------------------

fn dest_id(u: &str, h: &str, p: &str) -> kopiur_api::common::ResolvedIdentity {
    kopiur_api::common::ResolvedIdentity {
        username: u.into(),
        hostname: h.into(),
        source_path: Some(p.into()),
    }
}

#[test]
fn empty_selection_overlaps_every_destination_identity() {
    let ids = [dest_id("pg", "billing", "/pvc/data")];
    match overlap_verdict(&[], &[], &ids, false) {
        OverlapVerdict::Warn { identities } => {
            assert_eq!(identities, vec!["pg@billing:/pvc/data".to_string()]);
        }
        other => panic!("expected Warn, got {other:?}"),
    }
}

#[test]
fn overlap_with_mirror_source_pruning_stalls() {
    let ids = [dest_id("pg", "billing", "/pvc/data")];
    assert!(matches!(
        overlap_verdict(&[], &[], &ids, true),
        OverlapVerdict::Stall { .. }
    ));
}

#[test]
fn include_glob_narrows_and_exclude_clears_the_overlap() {
    let ids = [
        dest_id("pg-main", "billing", "/pvc/data"),
        dest_id("redis", "cache", "/pvc/redis"),
    ];
    let include = [IdentityMatcher {
        username: Some("pg-*".into()),
        ..Default::default()
    }];
    match overlap_verdict(&include, &[], &ids, false) {
        OverlapVerdict::Warn { identities } => {
            assert_eq!(identities, vec!["pg-main@billing:/pvc/data".to_string()]);
        }
        other => panic!("expected Warn, got {other:?}"),
    }
    // Excluding the overlapping identity clears the verdict entirely.
    let exclude = [IdentityMatcher {
        username: Some("pg-*".into()),
        ..Default::default()
    }];
    assert_eq!(
        overlap_verdict(&include, &exclude, &ids, true),
        OverlapVerdict::None,
        "exclude wins — even under mirrorSource there is nothing to stall on"
    );
    // No destination identities at all: nothing to overlap.
    assert_eq!(overlap_verdict(&[], &[], &[], true), OverlapVerdict::None);
}

#[test]
fn policy_identities_cross_the_resolved_identity_with_every_source() {
    let policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "daily", "namespace": "apps" },
        "spec": {
            "repository": { "name": "offsite-shared", "kind": "ClusterRepository" },
            "sources": [ { "pvc": { "name": "data" } } ],
        },
        "status": {
            "resolved": {
                "identity": { "username": "pg", "hostname": "apps" },
                "sources": [
                    { "pvc": "apps/data", "sourcePath": "/pvc/data" },
                    { "pvc": "apps/wal", "sourcePath": "/pvc/wal" },
                ],
            },
        },
    }))
    .expect("policy fixture");
    let ids = policy_resolved_identities(&policy);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].username, "pg");
    assert_eq!(ids[0].source_path.as_deref(), Some("/pvc/data"));
    assert_eq!(ids[1].source_path.as_deref(), Some("/pvc/wal"));

    // A never-resolved policy contributes nothing to collide with.
    let unresolved: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "new", "namespace": "apps" },
        "spec": {
            "repository": { "name": "offsite-shared", "kind": "ClusterRepository" },
            "sources": [ { "pvc": { "name": "data" } } ],
        },
    }))
    .expect("policy fixture");
    assert!(policy_resolved_identities(&unresolved).is_empty());

    // The destination matcher: this policy targets the ClusterRepository dest.
    let dest_ref = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "offsite-shared".into(),
        namespace: None,
    };
    assert!(policy_targets_destination(&policy, &dest_ref, "backups"));
    let other = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "offsite-shared".into(),
        namespace: None,
    };
    assert!(
        !policy_targets_destination(&policy, &other, "backups"),
        "a namespaced dest ref never matches a ClusterRepository policy ref"
    );
}

// --- consts -----------------------------------------------------------------

#[test]
fn snapshot_replication_job_labels_are_group_prefixed() {
    // Group-prefixed wire strings, mirroring the api-side prefix test:
    // a typo'd prefix silently breaks the single-flight selector.
    for s in [
        SNAPSHOT_REPLICATION_INSTANCE_LABEL,
        SNAPSHOT_REPLICATION_SLOT_ANNOTATION,
    ] {
        assert!(
            s.starts_with("kopiur.home-operations.com/"),
            "{s} must be group-prefixed"
        );
    }
    // The instance label IS the copy-CR label — one label, one meaning.
    assert_eq!(
        SNAPSHOT_REPLICATION_INSTANCE_LABEL,
        kopiur_api::consts::SNAPSHOT_REPLICATION_LABEL
    );
    assert_eq!(SNAPSHOT_REPLICATION_COMPONENT, "snapshot-replication");
}
