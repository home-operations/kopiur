use super::*;

/// #458: the ordering rules of [`newest_index_blob_observation`], in both
/// directions plus every degenerate input. The whole point is that the
/// count may only move FORWARD in time, never merely "to whatever was
/// written last".
#[test]
fn newest_index_blob_observation_picks_the_fresher_side_either_way() {
    // Post-maintenance recount is newer: adopt it (the #458 fix — 8000
    // pre-compaction blobs become the real 312).
    let obs = newest_index_blob_observation(
        Some((8000, Some("2026-06-01T00:00:00Z"))),
        Some((312, "2026-06-02T09:30:00Z")),
    )
    .expect("an observation");
    assert_eq!(
        (obs.count, obs.observed_at),
        (312, Some("2026-06-02T09:30:00Z"))
    );

    // Bootstrap ran later: its count is the fresher one. Adopting the
    // maintenance recount here would move the count BACKWARDS in time.
    let obs = newest_index_blob_observation(
        Some((900, Some("2026-06-03T00:00:00Z"))),
        Some((312, "2026-06-02T09:30:00Z")),
    )
    .expect("an observation");
    assert_eq!(obs.count, 900);

    // Identical timestamps resolve to the repository's own value, so a
    // steady-state pass re-writes what it already holds and the guarded
    // patch is a no-op (no self-triggered reconcile).
    let obs = newest_index_blob_observation(
        Some((312, Some("2026-06-02T09:30:00Z"))),
        Some((999, "2026-06-02T09:30:00Z")),
    )
    .expect("an observation");
    assert_eq!(obs.count, 312);
}

#[test]
fn newest_index_blob_observation_handles_missing_and_malformed_stamps() {
    // A pre-#458 status: a count with no stamp loses to a stamped recount,
    // and the write then supplies the missing stamp (so this resolves once).
    let obs =
        newest_index_blob_observation(Some((8000, None)), Some((312, "2026-06-02T09:30:00Z")))
            .expect("an observation");
    assert_eq!(
        (obs.count, obs.observed_at),
        (312, Some("2026-06-02T09:30:00Z"))
    );

    // A malformed recount stamp cannot be PROVEN newer, so it loses: a
    // stale count beats one that moved on the strength of a bad timestamp.
    let obs = newest_index_blob_observation(
        Some((8000, Some("2026-06-01T00:00:00Z"))),
        Some((312, "last tuesday")),
    )
    .expect("an observation");
    assert_eq!(obs.count, 8000);

    // A malformed REPOSITORY stamp is of unknown age, so the stamped
    // recount wins.
    let obs = newest_index_blob_observation(
        Some((8000, Some("nonsense"))),
        Some((312, "2026-06-02T09:30:00Z")),
    )
    .expect("an observation");
    assert_eq!(obs.count, 312);
}

/// Not-in-store must leave the bootstrap value standing, and "no
/// observation at all" must stay `None` — never a zero count, which would
/// read as a perfectly healthy index and silently clear a real warning.
#[test]
fn newest_index_blob_observation_without_a_recount_is_a_no_op() {
    let obs = newest_index_blob_observation(Some((8000, Some("2026-06-01T00:00:00Z"))), None)
        .expect("an observation");
    assert_eq!(
        (obs.count, obs.observed_at),
        (8000, Some("2026-06-01T00:00:00Z"))
    );
    assert!(newest_index_blob_observation(None, None).is_none());

    // A repository with no count of its own adopts the recount outright.
    let obs = newest_index_blob_observation(None, Some((312, "2026-06-02T09:30:00Z")))
        .expect("an observation");
    assert_eq!(obs.count, 312);
}

/// #458 end to end on the controller side: a steady-state pass that sees a
/// fresher post-maintenance recount adopts it, clears the stale
/// `IndexBlobHealth` warning, and writes BOTH the count and its timestamp —
/// a partial `storageStats` merge, so `snapshotCount` survives.
#[test]
fn fold_index_blob_recount_adopts_a_fresher_recount() {
    let stats = StorageStats {
        snapshot_count: Some(40),
        index_blob_count: Some(8000),
        index_blob_count_at: Some("2026-06-01T00:00:00Z".into()),
        ..Default::default()
    };
    let fold = fold_index_blob_recount(
        vec![cond("False")],
        Some(&stats),
        Some((312, "2026-06-02T09:30:00Z")),
        1000,
        Some(3),
    );
    let patch = fold.storage_stats.expect("a storageStats patch");
    assert_eq!(patch["indexBlobCount"], 312);
    assert_eq!(patch["indexBlobCountAt"], "2026-06-02T09:30:00Z");
    assert!(
        patch.get("snapshotCount").is_none(),
        "a PARTIAL merge: the fold must not restate (or clear) snapshotCount"
    );
    let c = fold
        .conditions
        .iter()
        .find(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION)
        .expect("the condition");
    assert_eq!(c.status, "True", "312 blobs is under the 1000 threshold");
    assert_eq!(c.reason, INDEX_BLOBS_HEALTHY_REASON);
    assert!(fold.event.is_none(), "healthy fires no Warning");
}

/// No recount available — an unsynced cache, or a covering `Maintenance`
/// the namespace-scoped informer cannot see — must leave the bootstrap
/// observation standing. The write is the value already held, so the
/// guarded status patch is a no-op rather than a hot loop.
#[test]
fn fold_index_blob_recount_without_a_recount_restates_the_bootstrap_value() {
    let stats = StorageStats {
        index_blob_count: Some(8000),
        index_blob_count_at: Some("2026-06-01T00:00:00Z".into()),
        ..Default::default()
    };
    let fold = fold_index_blob_recount(vec![], Some(&stats), None, 1000, Some(3));
    let patch = fold.storage_stats.expect("a storageStats patch");
    assert_eq!(patch["indexBlobCount"], 8000);
    assert_eq!(patch["indexBlobCountAt"], "2026-06-01T00:00:00Z");
    // ...and the warning it deserves still fires (first crossing).
    let ev = fold.event.expect("the first crossing warns");
    assert_eq!(ev.reason, TOO_MANY_INDEX_BLOBS_REASON);
}

/// Nothing observed at all: no `storageStats` touched and the conditions
/// handed in come back verbatim. A zero count here would read as a
/// perfectly healthy index and silently clear a real warning.
#[test]
fn fold_index_blob_recount_with_no_observation_is_a_pure_no_op() {
    let fold = fold_index_blob_recount(vec![cond("False")], None, None, 1000, Some(3));
    assert!(fold.storage_stats.is_none());
    assert!(fold.event.is_none());
    assert_eq!(fold.conditions.len(), 1);
    assert_eq!(fold.conditions[0].status, "False");

    // A repository with an EMPTY storageStats is the same case.
    let empty = StorageStats::default();
    assert!(
        fold_index_blob_recount(vec![], Some(&empty), None, 1000, None)
            .storage_stats
            .is_none()
    );
}

/// A repository with no count of its own adopts the recount outright, and
/// an over-threshold recount warns — the recount is a real observation, not
/// a second-class one.
#[test]
fn fold_index_blob_recount_adopts_a_recount_on_a_countless_repository() {
    let fold = fold_index_blob_recount(
        vec![],
        None,
        Some((4200, "2026-06-02T09:30:00Z")),
        1000,
        Some(1),
    );
    let patch = fold.storage_stats.expect("a storageStats patch");
    assert_eq!(patch["indexBlobCount"], 4200);
    let ev = fold.event.expect("over threshold warns");
    assert!(ev.message.contains("4200"));
}

/// The steady-state WIRING, not just the decision: what both repository
/// arms actually send. A fold with an observation must carry the folded
/// conditions AND the partial `storageStats` in one patch; a fold without
/// one must send conditions alone, so a repository that has never been
/// counted does not get a `storageStats` key invented for it.
#[test]
fn fold_status_patch_carries_conditions_and_storage_stats_together() {
    let stats = StorageStats {
        snapshot_count: Some(40),
        index_blob_count: Some(8000),
        index_blob_count_at: Some("2026-06-01T00:00:00Z".into()),
        ..Default::default()
    };
    let fold = fold_index_blob_recount(
        vec![cond("False")],
        Some(&stats),
        Some((312, "2026-06-02T09:30:00Z")),
        1000,
        Some(3),
    );
    let patch = fold.status_patch();
    assert_eq!(patch["storageStats"]["indexBlobCount"], 312);
    assert_eq!(
        patch["storageStats"]["indexBlobCountAt"],
        "2026-06-02T09:30:00Z"
    );
    assert!(
        patch["storageStats"].get("snapshotCount").is_none(),
        "a PARTIAL storageStats merge: restating it would be how snapshotCount gets wiped"
    );
    // The conditions in the patch are the FOLDED ones — the same array the
    // arm then hands to `ensure_*_maintenance`, since a status patch
    // replaces the whole array.
    let conds = patch["conditions"]
        .as_array()
        .expect("conditions is an array");
    let c = conds
        .iter()
        .find(|c| c["type"] == INDEX_BLOB_HEALTH_CONDITION)
        .expect("the folded IndexBlobHealth condition");
    assert_eq!(c["status"], "True", "312 blobs cleared the stale warning");
    assert_eq!(
        serde_json::to_value(&fold.conditions).unwrap(),
        patch["conditions"],
        "the patch must carry the fold's own conditions, not a re-read copy"
    );

    // Nothing observed: conditions only, no invented storageStats.
    let bare = fold_index_blob_recount(vec![cond("False")], None, None, 1000, Some(3));
    let patch = bare.status_patch();
    assert!(
        patch
            .as_object()
            .expect("patch")
            .get("storageStats")
            .is_none()
    );
    assert!(patch["conditions"].is_array());
}
