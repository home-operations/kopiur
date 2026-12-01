use super::*;

fn fanned_backup(name: &str, pvc: &str, end: DateTime<Utc>) -> Snapshot {
    let mut b = succeeded_backup(name, end);
    b.spec.source = Some(kopiur_api::SnapshotSourceRef {
        source_index: 0,
        target: kopiur_api::SnapshotSourceTarget::Pvc(kopiur_api::PvcTargetRef {
            namespace: "ns".into(),
            name: pvc.into(),
        }),
        group: None,
    });
    b
}

// --- #346: GFS is per SOURCE, not per policy ---------------------------

#[test]
fn retention_keeps_n_days_per_pvc_not_n_days_across_all_of_them() {
    // The data-loss bug the fan-out would introduce. `select_kept` has no
    // grouping key, so one flat pass over a 3-PVC × 3-day population under
    // `keepDaily: 3` would keep 3 SNAPSHOTS TOTAL — one day — and delete the
    // other 6, silently destroying two days of every volume.
    let day = |d: u32| Utc.with_ymd_and_hms(2026, 8, d, 2, 0, 0).unwrap();
    let mut backups = Vec::new();
    for pvc in ["a", "b", "c"] {
        for d in 3..=5 {
            backups.push(fanned_backup(&format!("{pvc}-{d}"), pvc, day(d)));
        }
    }
    let del = backups_to_delete(&backups, &policy(None, Some(3)), false);
    assert!(
        del.is_empty(),
        "3 days × 3 PVCs under keepDaily=3 must keep everything, got deletes: {del:?}"
    );

    // And the bucketing really is per PVC: a 4th day evicts the oldest of
    // EACH volume, not three days of one.
    for pvc in ["a", "b", "c"] {
        backups.push(fanned_backup(&format!("{pvc}-6"), pvc, day(6)));
    }
    let del: std::collections::BTreeSet<String> =
        backups_to_delete(&backups, &policy(None, Some(3)), false)
            .into_iter()
            .collect();
    assert_eq!(
        del,
        ["a-3".to_string(), "b-3".to_string(), "c-3".to_string()]
            .into_iter()
            .collect()
    );
}

#[test]
fn an_unfanned_policy_is_a_single_bucket_and_behaves_as_before() {
    // The compatibility half: every existing single-source policy has no
    // `spec.source`, shares the empty key, and must be untouched.
    let day = |d: u32| Utc.with_ymd_and_hms(2026, 8, d, 2, 0, 0).unwrap();
    let backups: Vec<Snapshot> = (1..=4)
        .map(|d| succeeded_backup(&format!("d{d}"), day(d)))
        .collect();
    for b in &backups {
        assert_eq!(retention_group_key(b, false), "");
    }
    let del = backups_to_delete(&backups, &policy(None, Some(2)), false);
    assert_eq!(del.len(), 2, "keepDaily=2 over 4 days deletes the oldest 2");
}

// --- #351: Unchanged is a success that owns nothing --------------------

#[test]
fn unchanged_breaks_the_consecutive_failure_streak() {
    // A run that read the source and found it identical is proof the backup
    // path works, so it must reset the streak exactly like a Succeeded run.
    // Without this the streak freezes at its last value and
    // `KopiurBackupFailing` can never clear for a policy that recovered and
    // then went quiet.
    let t = |h: u32| Utc.with_ymd_and_hms(2026, 8, 5, h, 0, 0).unwrap();
    let backups = [
        unchanged_backup("newest", t(6)),
        failed_backup("f2", t(5)),
        failed_backup("f1", t(4)),
    ];
    assert_eq!(consecutive_failures(backups.iter()), 0);

    // ...and failures AFTER the unchanged run still count.
    let backups = [
        failed_backup("f3", t(7)),
        unchanged_backup("u", t(6)),
        failed_backup("f2", t(5)),
    ];
    assert_eq!(consecutive_failures(backups.iter()), 1);
}

#[test]
fn unchanged_never_participates_in_gfs_retention() {
    // It holds no restore point, so it must not occupy a GFS slot and evict
    // one that does. `retention_view` already gates on Succeeded + a
    // recorded status.snapshot; this pins that behavior against the new phase.
    let t = |d: u32| Utc.with_ymd_and_hms(2026, 8, d, 2, 0, 0).unwrap();
    let real = succeeded_backup("real", t(1));
    let dedup = unchanged_backup("dedup", t(2));
    assert!(retention_view(&dedup).is_none());

    // keepLatest: 1 with one real + one unchanged must keep the REAL one.
    let del = backups_to_delete(&[real, dedup], &policy(Some(1), None), false);
    assert!(
        del.is_empty(),
        "the only real snapshot must survive keepLatest=1, got {del:?}"
    );
}

#[test]
fn daily_policy_keeps_one_per_day() {
    let backups = vec![
        succeeded_backup("d24", at(2026, 5, 24)),
        succeeded_backup("d23", at(2026, 5, 23)),
        succeeded_backup("d22", at(2026, 5, 22)),
    ];
    // keepDaily:2 → newest two days kept, oldest deleted.
    let del = backups_to_delete(&backups, &policy(None, Some(2)), false);
    assert_eq!(del, vec!["d22".to_string()]);
}

#[test]
fn non_terminal_backups_are_ignored() {
    // A Running backup has no end time and is not Succeeded → not a
    // retention candidate, so it is never returned for deletion.
    let mut running = Snapshot::new(
        "running",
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
    running.status = Some(SnapshotStatus {
        phase: Some(SnapshotPhase::Running),
        ..Default::default()
    });
    let succeeded = succeeded_backup("done", at(2026, 5, 24));
    let del = backups_to_delete(&[running, succeeded], &policy(Some(1), None), false);
    assert!(del.is_empty(), "single succeeded kept, running ignored");
}

#[test]
fn empty_policy_marks_all_succeeded_for_deletion() {
    let backups = vec![
        succeeded_backup("a", at(2026, 5, 24)),
        succeeded_backup("b", at(2026, 5, 23)),
    ];
    let del: BTreeSet<String> = backups_to_delete(&backups, &Retention::default(), false)
        .into_iter()
        .collect();
    assert_eq!(
        del,
        ["a".to_string(), "b".to_string()].into_iter().collect()
    );
}

#[test]
fn pinned_snapshot_is_never_pruned_by_gfs() {
    // §13(c): a pinned Snapshot is exempt — keepLatest:1 would delete the older
    // ones, but the pinned one survives.
    let mut pinned = succeeded_backup("pinned", at(2026, 5, 20));
    pinned.spec.pin = true;
    let backups = vec![
        succeeded_backup("newest", at(2026, 5, 24)),
        pinned,
        succeeded_backup("old", at(2026, 5, 19)),
    ];
    let del: BTreeSet<String> = backups_to_delete(&backups, &policy(Some(1), None), false)
        .into_iter()
        .collect();
    assert!(del.contains("old"), "unpinned old snapshot is pruned");
    assert!(!del.contains("pinned"), "pinned snapshot is never pruned");
    assert!(!del.contains("newest"));
}

#[test]
fn latest_successful_end_time_is_the_max_succeeded() {
    // §3: the lastSuccessfulSnapshot is the newest Succeeded endTime; failures
    // and an empty set don't count.
    let backups = vec![
        succeeded_backup("a", at(2026, 5, 22)),
        succeeded_backup("b", at(2026, 5, 24)),
        failed_backup("f", at(2026, 5, 25)),
    ];
    assert_eq!(
        latest_successful_end_time(&backups),
        Some(at(2026, 5, 24).to_rfc3339())
    );
    assert_eq!(latest_successful_end_time(&[]), None);
    assert_eq!(
        latest_successful_end_time(&[failed_backup("f", at(2026, 5, 25))]),
        None
    );
}
