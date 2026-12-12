use super::*;

fn manual_failed(name: &str, end: DateTime<Utc>) -> Snapshot {
    let mut b = failed_backup(name, end);
    if let Some(s) = b.status.as_mut() {
        s.origin = Some(Origin::Manual);
    }
    b
}

/// #695: failed MANUAL runs carry no schedule label, so no schedule's
/// `failedJobsHistoryLimit` ever counted them and they accumulated without
/// bound. The policy now bounds them by the flat default, newest kept.
#[test]
fn failed_manual_runs_beyond_the_history_limit_are_pruned_oldest_first() {
    let t = |h: u32| Utc.with_ymd_and_hms(2026, 10, 20, h, 0, 0).unwrap();
    let rows: Vec<Snapshot> = (0..14)
        .map(|i| manual_failed(&format!("m{i}"), t(i)))
        .collect();
    let limit = kopiur_api::consts::effective_failed_jobs_history_limit(None);
    let mut pruned = manual_failed_snapshots_to_prune(&rows, limit, |_| true);
    pruned.sort();
    assert_eq!(
        pruned,
        vec!["m0", "m1", "m2", "m3"],
        "the 4 oldest beyond 10"
    );
    assert!(manual_failed_snapshots_to_prune(&rows[..10], limit, |_| true).is_empty());
}

#[test]
fn the_manual_failure_bound_leaves_scheduled_artifacts_and_terminating_rows_alone() {
    let t = |h: u32| Utc.with_ymd_and_hms(2026, 10, 20, h, 0, 0).unwrap();
    // Scheduled failures: their schedule's own (configurable) limit owns them.
    let mut scheduled = failed_backup("sched-old", t(0));
    scheduled.metadata.labels = Some(
        [(
            kopiur_api::consts::SCHEDULE_LABEL.to_string(),
            "hourly".to_string(),
        )]
        .into(),
    );
    // A manual-origin row that still carries a schedule label is the
    // schedule's, too — never double-counted.
    let mut labelled_manual = manual_failed("labelled", t(0));
    labelled_manual.metadata.labels = scheduled.metadata.labels.clone();
    // A failed run that owns a kopia snapshot must never be auto-deleted.
    let mut with_artifact = manual_failed("artifact", t(0));
    with_artifact.status.as_mut().unwrap().snapshot =
        succeeded_backup("x", t(0)).status.unwrap().snapshot;
    // Already terminating.
    let mut terminating = manual_failed("terminating", t(0));
    terminating.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
        ));
    let mut rows = vec![scheduled, labelled_manual, with_artifact, terminating];
    rows.extend((1..=3).map(|i| manual_failed(&format!("m{i}"), t(i))));
    let mut pruned = manual_failed_snapshots_to_prune(&rows, 1, |_| true);
    pruned.sort();
    assert_eq!(
        pruned,
        vec!["m1".to_string(), "m2".to_string()],
        "only the plain manual failures are bounded; m3 (newest) is kept"
    );
}

#[test]
fn unchanged_rows_are_bounded_by_the_history_limit() {
    // Neither GFS (no manifest) nor failedJobsHistoryLimit (only counts
    // Failed) bounds these, so an hourly schedule over static data would
    // accrue them forever.
    let t = |h: u32| Utc.with_ymd_and_hms(2026, 8, 5, h, 0, 0).unwrap();
    let rows: Vec<Snapshot> = (0..5)
        .map(|i| unchanged_backup(&format!("u{i}"), t(i)))
        .collect();
    let pruned = unchanged_snapshots_to_prune(&rows, 2, false);
    // Newest two kept (u4, u3); the three oldest pruned.
    assert_eq!(pruned.len(), 3);
    assert!(!pruned.contains(&"u4".to_string()));
    assert!(!pruned.contains(&"u3".to_string()));
    assert!(pruned.contains(&"u0".to_string()));
}

#[test]
fn the_history_bound_ignores_other_phases_and_terminating_rows() {
    let t = |h: u32| Utc.with_ymd_and_hms(2026, 8, 5, h, 0, 0).unwrap();
    let mut terminating = unchanged_backup("draining", t(0));
    terminating.metadata.deletion_timestamp = Some(
        k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(k8s_openapi::jiff::Timestamp::now()),
    );
    let rows = vec![
        succeeded_backup("real", t(3)),
        failed_backup("bad", t(2)),
        terminating,
    ];
    // Limit 0 would prune every Unchanged row — but none of these qualify.
    assert!(unchanged_snapshots_to_prune(&rows, 0, false).is_empty());
}

#[test]
fn consecutive_failures_counts_trailing_failures_before_last_success() {
    // Newest→oldest: Fail(26), Fail(25), Succeed(24), Fail(23) → 2.
    let backups = vec![
        failed_backup("f23", at(2026, 5, 23)),
        succeeded_backup("s24", at(2026, 5, 24)),
        failed_backup("f25", at(2026, 5, 25)),
        failed_backup("f26", at(2026, 5, 26)),
    ];
    assert_eq!(consecutive_failures(&backups), 2);
    // All succeeded → 0.
    assert_eq!(
        consecutive_failures(&[succeeded_backup("s", at(2026, 5, 24))]),
        0
    );
    // All failed → counts them all.
    assert_eq!(
        consecutive_failures(&[
            failed_backup("f1", at(2026, 5, 24)),
            failed_backup("f2", at(2026, 5, 25)),
        ]),
        2
    );
    // No terminal backups (e.g. only Running/Pending) → 0.
    assert_eq!(consecutive_failures(&[] as &[Snapshot]), 0);
}

#[test]
fn rfc3339_unix_secs_parses_last_verified_and_rejects_garbage() {
    // 2023-11-14T22:13:20Z == 1_700_000_000 (the value status.lastVerified
    // carries → kopiur_snapshot_verified_timestamp_seconds).
    assert_eq!(
        rfc3339_unix_secs("2023-11-14T22:13:20Z"),
        Some(1_700_000_000)
    );
    // Offset timestamps normalize to the same instant.
    assert_eq!(
        rfc3339_unix_secs("2023-11-14T23:13:20+01:00"),
        Some(1_700_000_000)
    );
    // Malformed → None (gauge stays unset rather than crashing the reconcile).
    assert_eq!(rfc3339_unix_secs("not-a-timestamp"), None);
    assert_eq!(rfc3339_unix_secs(""), None);
}

#[test]
fn keeps_newest_deletes_rest_via_retention_kernel() {
    let backups = vec![
        succeeded_backup("d24", at(2026, 5, 24)),
        succeeded_backup("d23", at(2026, 5, 23)),
        succeeded_backup("d22", at(2026, 5, 22)),
    ];
    let del: BTreeSet<String> = backups_to_delete(&backups, &policy(Some(1), None), false)
        .into_iter()
        .collect();
    assert_eq!(
        del,
        ["d23".to_string(), "d22".to_string()].into_iter().collect()
    );
}
