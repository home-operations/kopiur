use super::*;

// --- pinned_repo_key / repo_label -----------------------------------------

#[test]
fn pinned_repo_key_shapes() {
    assert_eq!(
        pinned_repo_key(&repo(RepositoryKind::Repository, Some("backups"), "nas")),
        "repository:backups/nas"
    );
    assert_eq!(
        pinned_repo_key(&repo(RepositoryKind::ClusterRepository, None, "shared")),
        "clusterrepository:shared"
    );
}

#[test]
fn pinned_repo_key_distinguishes_namespace_and_kind() {
    let a = repo(RepositoryKind::Repository, Some("ns-a"), "nas");
    let b = repo(RepositoryKind::Repository, Some("ns-b"), "nas");
    let c = repo(RepositoryKind::ClusterRepository, None, "nas");
    assert_ne!(pinned_repo_key(&a), pinned_repo_key(&b));
    assert_ne!(pinned_repo_key(&a), pinned_repo_key(&c));
}

#[test]
fn repo_label_is_short_and_deterministic() {
    let r = repo(RepositoryKind::Repository, Some("backups"), "nas-primary");
    let label = repo_label(&r);
    assert!(label.len() <= 63, "{} chars", label.len());
    assert_eq!(label, repo_label(&r));
    // A different namespace (same name) must still produce a distinct label
    // (the hash covers the full key, not just the name).
    let other_ns = repo(RepositoryKind::Repository, Some("other"), "nas-primary");
    assert_ne!(label, repo_label(&other_ns));
}

// --- repo_matches: status pin → spec pin → match-all -----------------

#[test]
fn repo_matches_spec_pin_decides_when_status_pin_is_absent() {
    // A replication copy CR / multi-repo fan-out child carries
    // `spec.repository` from CREATE, before any status lands: it must
    // match ONLY its pinned repository's key — never every key (the
    // pre-spec-pin unpinned window would have counted it toward every
    // repository's breaker).
    let pinned = repo(RepositoryKind::Repository, Some("backups"), "nas");
    let mut backup = Snapshot::new(
        "copy",
        SnapshotSpec {
            repository: Some(pinned.clone()),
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
    assert!(repo_matches(&backup, &pinned_repo_key(&pinned)));
    let other = repo(RepositoryKind::ClusterRepository, None, "offsite");
    assert!(!repo_matches(&backup, &pinned_repo_key(&other)));

    // The run-time status pin stays authoritative once present: a stale or
    // divergent spec pin must not override what the run actually targeted.
    backup.status = Some(kopiur_api::snapshot::SnapshotStatus {
        resolved: Some(kopiur_api::snapshot::ResolvedSnapshot {
            repository: Some(other.clone()),
            ..Default::default()
        }),
        ..Default::default()
    });
    assert!(repo_matches(&backup, &pinned_repo_key(&other)));
    assert!(!repo_matches(&backup, &pinned_repo_key(&pinned)));
}

#[test]
fn repo_matches_with_neither_pin_matches_every_key() {
    // Legacy pre-#255 rows: conservative over-count into every batch.
    let backup = Snapshot::new(
        "legacy",
        SnapshotSpec {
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
    for key in ["repository:backups/nas", "clusterrepository:offsite"] {
        assert!(repo_matches(&backup, key), "{key}");
    }
}
