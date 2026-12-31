use super::*;

const START: &str = "2026-06-19T05:54:19Z";

fn entry(id: &str, path: &str, start: &str) -> SnapshotListEntry {
    kopiur_kopia::testutil::entry(id)
        .source("mydb", "prod", path)
        .at(start)
        .build()
}

fn item(id: &str, anchor: SnapshotAnchor) -> SnapshotDeleteItem {
    SnapshotDeleteItem {
        snapshot_id: id.into(),
        anchor,
        owned_elsewhere: Vec::new(),
    }
}

fn anchored(path: &str, start: Option<&str>) -> SnapshotAnchor {
    SnapshotAnchor {
        source_path: path.into(),
        start_time: start.map(str::to_string),
        username: Some("mydb".into()),
        hostname: Some("prod".into()),
    }
}

/// #935: `lost` is gone and was copied again as `recopied`, which has its own
/// `Snapshot`. Deleting the old one must not take the new copy with it.
#[test]
fn heal_never_resolves_to_a_snapshot_another_cr_owns() {
    let listing = vec![entry("recopied", "/p", START)];
    let mut lost = item("lost", anchored("/p", Some(START)));
    lost.owned_elsewhere = vec!["recopied".into()];
    let plan = plan_batch_delete(&[lost], &listing);
    assert!(plan.ids.is_empty(), "{plan:?}");
    assert_eq!(plan.already_absent, [0]);
    assert_eq!(plan.owned_elsewhere[0].live, "recopied");
}

/// Two CRs whose ids are BOTH outdated name each other. Neither id exists, so
/// neither may stop the heal, or the live snapshot would be left without owner.
#[test]
fn an_outdated_owner_does_not_block_the_heal() {
    let listing = vec![entry("live", "/p", START)];
    let mut a = item("old-a", anchored("/p", Some(START)));
    a.owned_elsewhere = vec!["old-b".into()];
    let mut b = item("old-b", anchored("/p", Some(START)));
    b.owned_elsewhere = vec!["old-a".into()];
    let plan = plan_batch_delete(&[a, b], &listing);
    assert_eq!(plan.ids, ["live"], "{plan:?}");
    assert!(plan.owned_elsewhere.is_empty(), "nothing to report as kept");
}

#[test]
fn present_ids_are_deleted_absent_ones_are_already_done() {
    let listing = vec![entry("a", "/p/a", START), entry("c", "/p/c", START)];
    let items = [
        item("a", SnapshotAnchor::default()),
        item("gone", SnapshotAnchor::default()),
        item("c", SnapshotAnchor::default()),
    ];
    let plan = plan_batch_delete(&items, &listing);
    assert_eq!(plan.ids, ["a", "c"]);
    assert_eq!(plan.members_of, [vec![0], vec![2]]);
    assert_eq!(plan.already_absent, [1]);
    assert!(plan.healed.is_empty());
}

#[test]
fn members_sharing_one_manifest_dedupe_to_one_id() {
    let listing = vec![entry("same", "/p", START)];
    let items = [
        item("same", SnapshotAnchor::default()),
        item("same", SnapshotAnchor::default()),
    ];
    let plan = plan_batch_delete(&items, &listing);
    assert_eq!(plan.ids, ["same"]);
    assert_eq!(plan.members_of, [vec![0, 1]]);
}

#[test]
fn stale_recorded_id_heals_to_the_live_manifest() {
    let listing = vec![entry("live", "/pvc/db", START)];
    let items = [item("stale", anchored("/pvc/db", Some(START)))];
    let plan = plan_batch_delete(&items, &listing);
    assert_eq!(plan.ids, ["live"]);
    assert!(plan.already_absent.is_empty());
    assert_eq!(
        plan.healed,
        [HealedId {
            member: 0,
            recorded: "stale".into(),
            live: "live".into(),
        }]
    );
}

/// Mid-rewrite, both the recorded manifest and its live rewrite exist and
/// share `(path, identity, startTime)`. Matching over the raw listing would
/// be AMBIGUOUS and orphan the live manifest. Excluding the member's own
/// recorded id reproduces the post-delete view the legacy path re-listed.
#[test]
fn recorded_and_live_both_present_deletes_both() {
    let listing = vec![
        entry("rec", "/pvc/db", START),
        entry("live", "/pvc/db", START),
    ];
    let items = [item("rec", anchored("/pvc/db", Some(START)))];
    let plan = plan_batch_delete(&items, &listing);
    assert_eq!(plan.ids, ["rec", "live"]);
    assert_eq!(plan.members_of, [vec![0], vec![0]]);
}

/// The data-loss gate: no `start_time` means no self-heal, even though a
/// path-only match would uniquely find another (newer, unrelated) snapshot.
#[test]
fn no_start_time_never_self_heals() {
    let listing = vec![entry("other", "/pvc/db", START)];
    let items = [item("stale", anchored("/pvc/db", None))];
    let plan = plan_batch_delete(&items, &listing);
    assert!(plan.ids.is_empty(), "must not delete an unrelated snapshot");
    assert_eq!(plan.already_absent, [0]);
}

#[test]
fn ambiguous_live_match_heals_nothing() {
    let listing = vec![entry("x", "/pvc/db", START), entry("y", "/pvc/db", START)];
    let items = [item("stale", anchored("/pvc/db", Some(START)))];
    let plan = plan_batch_delete(&items, &listing);
    assert!(plan.ids.is_empty());
    assert_eq!(plan.already_absent, [0]);
}

/// A checkpoint a `Snapshot` points at is a real manifest to delete, but a
/// checkpoint is never the "live" manifest the self-heal re-resolves to.
#[test]
fn checkpoints_are_deletable_but_never_heal_targets() {
    let mut ckpt = entry("ckpt", "/pvc/db", START);
    ckpt.incomplete = Some("checkpoint".into());
    let listing = vec![ckpt];
    let direct = plan_batch_delete(&[item("ckpt", SnapshotAnchor::default())], &listing);
    assert_eq!(direct.ids, ["ckpt"]);
    let heal = plan_batch_delete(&[item("stale", anchored("/pvc/db", Some(START)))], &listing);
    assert!(heal.ids.is_empty());
}

#[test]
fn self_heal_gate_is_start_time_alone() {
    assert!(!anchor_self_heal_allowed(&anchored("/p", None)));
    assert!(anchor_self_heal_allowed(&anchored("/p", Some(START))));
}
