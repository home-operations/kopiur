//! A delete must never heal onto a snapshot another CR owns (#935).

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

/// The heal anchor of the member named `old`, with `others` in the store.
fn old_anchor_start(old: Snapshot, others: Vec<Snapshot>) -> Option<String> {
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
    m.anchor.start_time.clone()
}

fn old() -> Snapshot {
    copy("old", "gone", Origin::Replicated, true)
}

/// The reported loop: a run re-copied a lost snapshot, retention then deletes
/// the older CR. Healing it would delete the new copy.
#[test]
fn heal_is_off_when_another_cr_owns_the_recopied_snapshot() {
    for origin in [
        Origin::Replicated,
        Origin::Adopted,
        Origin::Scheduled,
        Origin::Manual,
    ] {
        let start = old_anchor_start(old(), vec![copy("new", "recopied", origin, false)]);
        assert_eq!(start, None, "{origin:?}");
    }
    // The owner written with another RFC3339 spelling of the same instant.
    let mut new = copy("new", "recopied", Origin::Replicated, false);
    new.status.as_mut().unwrap().timing = Some(kopiur_api::SnapshotTiming {
        start_time: Some("2026-01-01T01:00:00+01:00".into()),
        ..Default::default()
    });
    assert_eq!(old_anchor_start(old(), vec![new]), None);
}

/// A row whose origin label a newer operator wrote may own data too.
#[test]
fn heal_is_off_for_an_owner_with_an_unreadable_origin() {
    let mut unknown = copy("new", "recopied", Origin::Replicated, false);
    unknown.status.as_mut().unwrap().origin = None;
    unknown.metadata.labels = Some(BTreeMap::from([(
        crate::consts::ORIGIN_LABEL.to_string(),
        "from-the-future".to_string(),
    )]));
    assert_eq!(old_anchor_start(old(), vec![unknown]), None);
}

/// An anchor from before identities were recorded heals on the path alone, so an
/// owner under any identity at that path has to stop it.
#[test]
fn heal_without_an_identity_is_off_for_any_owner_of_the_path() {
    let store = [Arc::new(copy("new", "recopied", Origin::Replicated, false))];
    let mut m = member("old", 1_700_000_000);
    m.anchor = SnapshotAnchor {
        source_path: "/data".into(),
        start_time: Some(START.into()),
        username: None,
        hostname: None,
    };
    let mut members = [m];
    crate::snapshot::batch::claims::close_heal_on_owned(&mut members, &store, KEY);
    assert_eq!(members[0].anchor.start_time, None);
}

/// What the heal exists for: the pin rewrote this CR's own id, and nothing else
/// claims the result.
#[test]
fn heal_stays_on_when_no_other_cr_owns_the_snapshot() {
    let on = Some(START.to_string());
    assert_eq!(old_anchor_start(old(), vec![]), on);
    // A catalog scan lists the rewritten id as a discovered row.
    let discovered = copy("scan", "rewritten", Origin::Discovered, false);
    assert_eq!(old_anchor_start(old(), vec![discovered]), on);
    // Another CR pinned to the very same (gone) id.
    let twin = copy("twin", "gone", Origin::Replicated, false);
    assert_eq!(old_anchor_start(old(), vec![twin]), on);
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
        old_anchor_start(old(), vec![later, other_user, other_repo]),
        on
    );
}
