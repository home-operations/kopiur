use super::*;

// -- I1: provenance gates on adopted / retention rows ---------------------

#[test]
fn retention_view_requires_controller_written_provenance() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    // A Succeeded row with NO status.snapshot must NOT participate in GFS. This
    // is the exact shape a HEAD `pin_adopted_row` would mint for a forged
    // `origin: adopted` label: phase pinned Succeeded, no provenance. Its
    // creationTimestamp fallback would otherwise claim a GFS bucket and displace
    // a real snapshot into the (breaker-exempt) retention delete set.
    let mut phantom = succeeded_backup("phantom", at(2026, 5, 24));
    let s = phantom.status.as_mut().unwrap();
    s.snapshot = None; // strip controller-written provenance
    s.timing = None; // force the creationTimestamp fallback path
    phantom.metadata.creation_timestamp = Some(Time(
        k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
    ));
    assert!(
        retention_view(&phantom).is_none(),
        "a Succeeded row without status.snapshot never enters GFS (HEAD returned \
             Some via the creationTimestamp fallback)"
    );
    // A genuine produced/adopted row (status.snapshot present) still enters GFS.
    assert!(retention_view(&succeeded_backup("real", at(2026, 5, 24))).is_some());
    // A phase written by a NEWER operator never enters GFS either: the losers
    // of a retention pass get DELETED from the repository, so a phase this
    // build cannot read must not be able to claim (or lose) a bucket.
    let mut future = succeeded_backup("future", at(2026, 5, 24));
    future.status.as_mut().unwrap().phase = Some(SnapshotPhase::Unknown("Quiescing".into()));
    assert!(retention_view(&future).is_none());
}

#[test]
fn has_history_requires_provenance_for_a_bare_adopted_label() {
    // A forged BARE `origin: adopted` label row (no status at all) must NOT
    // count as history — counting it would suppress a delete-then-recreated
    // policy's one on-demand catalog scan. On HEAD the `origin == Adopted` arm
    // set has_history from the label alone.
    let mut forged = succeeded_backup("forged", at(2026, 5, 24));
    forged.status = None; // bare row: label only, no controller-written status
    let mut labels = BTreeMap::new();
    labels.insert(
        crate::consts::ORIGIN_LABEL.to_string(),
        Origin::Adopted.label_value().to_string(),
    );
    forged.metadata.labels = Some(labels);
    assert_eq!(
        crate::snapshot::resolve_origin(&forged),
        Some(Origin::Adopted)
    );
    let (_ids, has_history) = own_snapshot_ids_and_history(&[forged]);
    assert!(
        !has_history,
        "a bare origin:adopted label with no status.snapshot is not history"
    );

    // A genuine adopted row (status.snapshot present) DOES count as history.
    let (_ids, has_history) =
        own_snapshot_ids_and_history(&[backup_with_origin("genuine", Origin::Adopted)]);
    assert!(has_history, "a controller-written adopted row is history");
}

#[test]
fn adopted_row_matches_candidate_guards_name_collision_strangers() {
    let row = |id: Option<&str>, origin: Option<&str>| {
        let mut b = Snapshot::new(
            "occupant",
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
        let mut labels = BTreeMap::new();
        if let Some(id) = id {
            labels.insert(crate::consts::SNAPSHOT_ID_LABEL.to_string(), id.to_string());
        }
        if let Some(o) = origin {
            labels.insert(crate::consts::ORIGIN_LABEL.to_string(), o.to_string());
        }
        b.metadata.labels = Some(labels);
        b
    };
    // Our adopted row (a prior wave's crash-before-status-patch) → matches.
    assert!(adopted_row_matches_candidate(
        &row(Some("abc"), Some("adopted")),
        "abc"
    ));
    // A discovered-origin occupant at the name is also a catalog row → matched.
    assert!(adopted_row_matches_candidate(
        &row(Some("abc"), Some("discovered")),
        "abc"
    ));
    // Wrong snapshot id → stranger (name collision on the first-16 id prefix).
    assert!(!adopted_row_matches_candidate(
        &row(Some("xyz"), Some("adopted")),
        "abc"
    ));
    // Non-catalog origin (a produced snapshot) → stranger.
    assert!(!adopted_row_matches_candidate(
        &row(Some("abc"), Some("scheduled")),
        "abc"
    ));
    // Missing labels entirely → stranger.
    assert!(!adopted_row_matches_candidate(&row(None, None), "abc"));
}

#[test]
fn partition_retention_prune_splits_live_delete_from_terminating_stamp() {
    let backups = vec![
        succeeded_backup("live", at(2026, 5, 22)),
        terminating(succeeded_backup("term-unstamped", at(2026, 5, 21)), false),
        terminating(succeeded_backup("term-stamped", at(2026, 5, 20)), true),
    ];
    let selected = vec![
        "live".to_string(),
        "term-unstamped".to_string(),
        "term-stamped".to_string(),
        "already-gone".to_string(), // selected but not in the live set → skip
    ];
    let (to_delete, to_stamp_only) = partition_retention_prune(&backups, &selected);
    // Live selected → normal stamp-then-delete.
    assert_eq!(to_delete, vec!["live".to_string()]);
    // Terminating + no pruned-by → stamp only (reclassify draining prune).
    assert_eq!(to_stamp_only, vec!["term-unstamped".to_string()]);
    // Terminating + already stamped, and the absent one, are in neither set.
}
