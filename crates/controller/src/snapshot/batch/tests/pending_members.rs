use super::*;

#[test]
fn pending_members_includes_a_plain_external_delete() {
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    ));
    let members = pending_members(
        &[s],
        KEY,
        alive,
        &HashSet::new(),
        NamespaceDeletePolicy::Delete,
    );
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].name, "a");
    assert_eq!(members[0].snapshot_id, "k-a");
    assert!(members[0].external);
    assert!(members[0].pinned, "a repo-pinned CR is `pinned`");
    assert!(
        !members[0].schedule_owned,
        "the fixture has no SnapshotSchedule ownerRef"
    );
}

#[test]
fn pending_members_flags_schedule_owned_from_the_owner_ref() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
    let mut backup = member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    );
    backup.metadata.owner_references = Some(vec![OwnerReference {
        api_version: crate::consts::API_VERSION.to_string(),
        kind: "SnapshotSchedule".to_string(),
        name: "nightly".to_string(),
        uid: "sched-uid".to_string(),
        controller: Some(true),
        ..Default::default()
    }]);
    let members = pending_members(
        &[Arc::new(backup)],
        KEY,
        alive,
        &HashSet::new(),
        NamespaceDeletePolicy::Delete,
    );
    assert_eq!(members.len(), 1);
    assert!(
        members[0].schedule_owned,
        "a SnapshotSchedule controller ownerRef sets `schedule_owned`"
    );
}

#[test]
fn pending_members_excludes_not_deleting() {
    let s = Arc::new(member_fixture(
        "a",
        false,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    ));
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty()
    );
}

#[test]
fn pending_members_excludes_finalizer_already_gone() {
    let s = Arc::new(member_fixture(
        "a",
        true,
        false,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    ));
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty()
    );
}

#[test]
fn pending_members_excludes_a_retain_plan() {
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Retain),
        false,
        false,
        true,
        Some(repo_ref()),
    ));
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty()
    );
}

#[test]
fn pending_members_excludes_skip_annotated() {
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        true,
        false,
        true,
        Some(repo_ref()),
    ));
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty()
    );
}

#[test]
fn pending_members_includes_operator_pruned_but_marks_it_non_external() {
    // An operator prune's plan (breaker=Allowed) is ALSO DeleteSnapshot for
    // policy: Delete (plan_prune never differs from plan_external in its
    // OUTPUT, only in bypassing the breaker/guard) — so it's dispatched in
    // the same batch Job for efficiency. `counts_toward_breaker` (a
    // separate, narrower function) is what excludes it from the breaker's
    // count; `external: false` here lets that downstream logic tell the
    // two apart without re-deriving pruned-by itself.
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        true,
        true,
        Some(repo_ref()),
    ));
    let members = pending_members(
        &[s],
        KEY,
        alive,
        &HashSet::new(),
        NamespaceDeletePolicy::Delete,
    );
    assert_eq!(members.len(), 1);
    assert!(!members[0].external);
}

#[test]
fn pending_members_excludes_missing_snapshot_id() {
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        false,
        Some(repo_ref()),
    ));
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty()
    );
}

#[test]
fn pending_members_excludes_a_different_repos_pin() {
    let other = repo(RepositoryKind::Repository, Some("other-ns"), "nas");
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(other),
    ));
    assert!(
        pending_members(
            &[s],
            KEY,
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .is_empty()
    );
}

#[test]
fn pending_members_unpinned_matches_every_key() {
    // Pre-#255: no pin at all. Conservative over-count — matches every key.
    let s = Arc::new(member_fixture(
        "a",
        true,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        None,
    ));
    let matched = pending_members(
        &[Arc::clone(&s)],
        KEY,
        alive,
        &HashSet::new(),
        NamespaceDeletePolicy::Delete,
    );
    assert_eq!(matched.len(), 1);
    assert!(
        !matched[0].pinned,
        "an unpinned CR is `pinned: false` — the FIRE set excludes it as a peer"
    );
    assert_eq!(
        pending_members(
            &[s],
            "clusterrepository:other",
            alive,
            &HashSet::new(),
            NamespaceDeletePolicy::Delete
        )
        .len(),
        1
    );
}
