//! A delete names the ids other CRs own, so its heal leaves them alone (#935).

use super::*;
use kopiur_api::common::ResolvedIdentity;
use kopiur_api::snapshot::{Origin, SnapshotInfo};

const START: &str = "2026-01-01T00:00:00Z";

/// A `Snapshot` recording manifest `id` for the shared identity and start time.
fn copy(name: &str, id: &str, origin: Origin, deleting: bool) -> Snapshot {
    let mut s = member_fixture(
        name,
        deleting,
        true,
        Some(DeletionPolicy::Delete),
        false,
        false,
        true,
        Some(repo_ref()),
    );
    let status = s.status.as_mut().unwrap();
    status.origin = Some(origin);
    status.timing = Some(kopiur_api::SnapshotTiming {
        start_time: Some(START.into()),
        ..Default::default()
    });
    status.snapshot = Some(SnapshotInfo {
        kopia_snapshot_id: id.into(),
        identity: ResolvedIdentity {
            username: "u".into(),
            hostname: "h".into(),
            source_path: Some("/data".into()),
        },
        description: None,
    });
    s
}

/// The ids the member named `old` must not heal onto, with `others` in the store.
fn owned_elsewhere(old: Snapshot, others: Vec<Snapshot>) -> Vec<String> {
    let store: Vec<Arc<Snapshot>> = std::iter::once(old).chain(others).map(Arc::new).collect();
    let members = pending_members(
        &store,
        KEY,
        alive,
        &HashSet::new(),
        NamespaceDeletePolicy::Delete,
    );
    let m = members.iter().find(|m| m.name == "old").expect("member");
    assert_eq!(m.snapshot_id, "gone", "its own id is still deleted");
    assert_eq!(m.anchor.start_time.as_deref(), Some(START), "heal stays on");
    m.owned_elsewhere.clone()
}

fn old() -> Snapshot {
    copy("old", "gone", Origin::Replicated, true)
}

/// The reported loop: a run re-copied a lost snapshot, retention then deletes
/// the older CR. Healing it would delete the new copy.
#[test]
fn another_cr_owning_the_recopied_snapshot_is_named() {
    for origin in [
        Origin::Replicated,
        Origin::Adopted,
        Origin::Scheduled,
        Origin::Manual,
    ] {
        let owned = owned_elsewhere(old(), vec![copy("new", "recopied", origin, false)]);
        assert_eq!(owned, ["recopied"], "{origin:?}");
    }
    // The owner written with another RFC3339 spelling of the same instant.
    let mut new = copy("new", "recopied", Origin::Replicated, false);
    new.status.as_mut().unwrap().timing = Some(kopiur_api::SnapshotTiming {
        start_time: Some("2026-01-01T01:00:00+01:00".into()),
        ..Default::default()
    });
    assert_eq!(owned_elsewhere(old(), vec![new]), ["recopied"]);
}

/// A row whose origin label a newer operator wrote may own data too.
#[test]
fn an_owner_with_an_unreadable_origin_is_named() {
    let mut unknown = copy("new", "recopied", Origin::Replicated, false);
    unknown.status.as_mut().unwrap().origin = None;
    unknown.metadata.labels = Some(BTreeMap::from([(
        crate::consts::ORIGIN_LABEL.to_string(),
        "from-the-future".to_string(),
    )]));
    assert_eq!(owned_elsewhere(old(), vec![unknown]), ["recopied"]);
}

/// An anchor from before identities were recorded heals on the path alone, so an
/// owner under any identity at that path has to stop it.
#[test]
fn without_an_identity_any_owner_of_the_path_is_named() {
    let store = [Arc::new(copy("new", "recopied", Origin::Replicated, false))];
    let mut m = member("old", 1_700_000_000);
    m.anchor = SnapshotAnchor {
        source_path: "/data".into(),
        start_time: Some(START.into()),
        username: None,
        hostname: None,
    };
    let mut members = [m];
    crate::snapshot::batch::claims::note_other_owners(&mut members, &store, KEY);
    assert_eq!(members[0].owned_elsewhere, ["recopied"]);
}

/// What the heal exists for: the pin rewrote this CR's own id, and nothing else
/// claims the result.
#[test]
fn unrelated_rows_are_not_owners() {
    let none: [&str; 0] = [];
    assert_eq!(owned_elsewhere(old(), vec![]), none);
    // A catalog scan lists the rewritten id as a discovered row.
    let discovered = copy("scan", "rewritten", Origin::Discovered, false);
    assert_eq!(owned_elsewhere(old(), vec![discovered]), none);
    // Another CR pinned to the very same (gone) id.
    let twin = copy("twin", "gone", Origin::Replicated, false);
    assert_eq!(owned_elsewhere(old(), vec![twin]), none);
    // Being removed because its own snapshot is gone.
    let mut leaving = copy("leaving", "x", Origin::Replicated, true);
    leaving.metadata.annotations = Some(BTreeMap::from([(
        kopiur_api::consts::PRUNED_BY_ANNOTATION.to_string(),
        kopiur_api::snapshot::PrunedBy::MissingCopy
            .annotation_value()
            .to_string(),
    )]));
    assert_eq!(owned_elsewhere(old(), vec![leaving]), none);
    // Another start time, another identity, another repository.
    let mut later = copy("later", "x", Origin::Replicated, false);
    later.status.as_mut().unwrap().timing = Some(kopiur_api::SnapshotTiming {
        start_time: Some("2026-01-02T00:00:00Z".into()),
        ..Default::default()
    });
    let mut other_user = copy("user", "x", Origin::Replicated, false);
    other_user
        .status
        .as_mut()
        .unwrap()
        .snapshot
        .as_mut()
        .unwrap()
        .identity
        .username = "v".into();
    let mut other_repo = copy("repo", "x", Origin::Replicated, false);
    other_repo
        .status
        .as_mut()
        .unwrap()
        .resolved
        .as_mut()
        .unwrap()
        .repository = Some(repo(RepositoryKind::Repository, Some("backups"), "second"));
    assert_eq!(
        owned_elsewhere(old(), vec![later, other_user, other_repo]),
        none
    );
}
