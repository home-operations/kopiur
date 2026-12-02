use super::*;

#[test]
fn schedule_patches_the_nested_schedule_suspend_path() {
    let p = patch_for(SuspendableKind::Schedule, true);
    assert_eq!(p["spec"]["schedule"]["suspend"], true);
    assert!(p["spec"].get("suspend").is_none());
}

#[test]
fn flat_kinds_patch_spec_suspend() {
    for kind in [
        SuspendableKind::Policy,
        SuspendableKind::Repository,
        SuspendableKind::ClusterRepository,
        SuspendableKind::Replication,
        SuspendableKind::SnapshotReplication,
    ] {
        let p = patch_for(kind, false);
        assert_eq!(p["spec"]["suspend"], false, "{kind:?}");
        assert!(p["spec"].get("schedule").is_none(), "{kind:?}");
    }
}

#[test]
fn every_kind_names_a_distinct_resource() {
    // The naming feeds `-o name`, the RBAC hint and the not-found message:
    // two kinds sharing a plural would send a user to the wrong resource.
    let kinds = [
        SuspendableKind::Policy,
        SuspendableKind::Schedule,
        SuspendableKind::Repository,
        SuspendableKind::ClusterRepository,
        SuspendableKind::Replication,
        SuspendableKind::SnapshotReplication,
    ];
    let mut plurals: Vec<&str> = kinds.iter().map(|k| kind_meta(*k).plural).collect();
    plurals.sort_unstable();
    let unique = plurals.len();
    plurals.dedup();
    assert_eq!(plurals.len(), unique, "{plurals:?}");
    assert_eq!(
        kind_meta(SuspendableKind::Replication).kind,
        "RepositoryReplication"
    );
    assert_eq!(
        kind_meta(SuspendableKind::SnapshotReplication).singular,
        "snapshotreplication"
    );
}
