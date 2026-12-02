//! Parsing captured `maintenance info` output: the runs history and the
//! reclaimed-bytes measurement (#458).

use super::*;

#[test]
fn parse_maintenance_info() {
    let m: MaintenanceInfo = serde_json::from_str(MAINTENANCE_INFO).unwrap();
    assert_eq!(m.owner, "root@desktop-8emkv7q");
    assert!(m.quick.enabled);
    assert!(m.full.enabled);
    assert_eq!(m.quick.interval, 3_600_000_000_000);
    assert_eq!(m.full.interval, 86_400_000_000_000);
    let sched = m.schedule.expect("schedule present");
    assert!(sched.next_full_maintenance.is_some());
    assert!(sched.next_quick_maintenance.is_some());
}

/// The `runs` history the previous test's `schedule` block also carries: kopia
/// DOES emit it (`cli/command_maintenance_info.go` embeds `maintenance.Schedule`),
/// and the operator's reclaimed-bytes figure is a diff over it.
#[test]
fn parse_maintenance_info_runs_history() {
    let m: MaintenanceInfo = serde_json::from_str(MAINTENANCE_INFO).unwrap();
    let sched = m.schedule.expect("schedule present");
    let gc = sched.runs.get("snapshot-gc").expect("snapshot-gc history");
    assert_eq!(gc.len(), 1);
    assert!(gc[0].success);
    assert!(gc[0].start.is_some());
    assert!(gc[0].end.is_some());
    // The extras decode by `kind`, and an extra we have no typed accessor for
    // (`snapshotGCStats`) still decodes rather than failing the parse.
    assert_eq!(gc[0].extra.len(), 1);
    assert_eq!(gc[0].extra[0].kind, "snapshotGCStats");
    assert_eq!(gc[0].extra[0].data["deletedContentSize"], 0);
    // ...and it is NOT reachable through a reclaimed-bytes accessor.
    assert!(gc[0].delete_unreferenced_packs_stats().is_none());
}

/// A fresh repository emits `"runs": null` (the Go field carries no
/// `omitempty`), which must decode to an empty map rather than failing the
/// parse of a `maintenance info` the mover's lease decision depends on.
#[test]
fn null_runs_history_decodes_as_empty() {
    let json = r#"{"owner":"u@h","quick":{"enabled":true,"interval":1},
        "full":{"enabled":false,"interval":0},
        "schedule":{"nextFullMaintenance":"2026-06-02T20:13:59Z",
                    "nextQuickMaintenance":"2026-06-01T21:13:59Z","runs":null}}"#;
    let m: MaintenanceInfo = serde_json::from_str(json).unwrap();
    assert!(m.schedule.expect("schedule").runs.is_empty());
}

/// `RunInfo.Success` is `json:"success,omitempty"`, so a FAILED run serializes
/// with the key absent — and `extra` is only populated on success. A failed run
/// must therefore decode as `success: false` and contribute nothing.
#[test]
fn failed_run_omits_success_and_is_not_counted() {
    let before: MaintenanceInfo = serde_json::from_str(
        r#"{"quick":{"enabled":true,"interval":1},"full":{"enabled":true,"interval":1},
            "schedule":{"runs":{}}}"#,
    )
    .unwrap();
    let after: MaintenanceInfo = serde_json::from_str(
        r#"{"quick":{"enabled":true,"interval":1},"full":{"enabled":true,"interval":1},
            "schedule":{"runs":{"full-delete-blobs":[
              {"start":"2026-06-01T20:00:00Z","end":"2026-06-01T20:00:01Z",
               "error":"unable to delete blob: permission denied"}]}}}"#,
    )
    .unwrap();
    let run = &after.schedule.as_ref().unwrap().runs["full-delete-blobs"][0];
    assert!(!run.success, "absent `success` means failed");
    assert_eq!(run.error, "unable to delete blob: permission denied");
    assert!(run.extra.is_empty());
    // Unknown, not zero: a failed run reclaimed an unmeasured amount.
    assert_eq!(reclaimed_bytes_since(&before, &after), None);
}

/// An `extra` kind a newer kopia invents must decode (no serde tag), and
/// `"data": null` — which kopia really does emit for the statless tasks
/// (`compactSingleEpochStats` in the captured fixture) — must not fail either.
#[test]
fn unknown_extra_kinds_and_null_data_decode() {
    let m: MaintenanceInfo = serde_json::from_str(MAINTENANCE_INFO_AFTER_FULL).unwrap();
    let runs = &m.schedule.as_ref().unwrap().runs;
    let single = &runs["compact-single-epoch"][0];
    assert_eq!(single.extra[0].kind, "compactSingleEpochStats");
    assert!(
        single.extra[0].data.is_null(),
        "kopia emits data: null here"
    );

    let future: MaintenanceRun = serde_json::from_str(
        r#"{"start":"2026-06-01T20:00:00Z","end":"2026-06-01T20:00:01Z","success":true,
            "extra":[{"kind":"teleportPacksStats","data":{"teleported":7}}]}"#,
    )
    .unwrap();
    assert_eq!(future.extra[0].kind, "teleportPacksStats");
    assert!(future.delete_unreferenced_packs_stats().is_none());

    // A run with no `end` at all — an in-flight entry, or a kopia that starts
    // eliding the zero time. Guaranteed by the `Option`, but every captured
    // fixture happens to carry `end`, so nothing else covers it.
    let running: MaintenanceRun =
        serde_json::from_str(r#"{"start":"2026-06-01T20:00:00Z","success":true}"#).unwrap();
    assert!(running.start.is_some());
    assert!(running.end.is_none());
    assert!(running.extra.is_empty());
}

/// The end-to-end claim of C5, against the two REAL captures: the delta over the
/// run history is the figure kopia's own `full-delete-blobs` reported.
#[test]
fn reclaimed_bytes_from_real_before_after_captures() {
    let before: MaintenanceInfo = serde_json::from_str(MAINTENANCE_INFO_BEFORE_FULL).unwrap();
    let after: MaintenanceInfo = serde_json::from_str(MAINTENANCE_INFO_AFTER_FULL).unwrap();

    // The premise: `before` already has a run history (kopia runs maintenance at
    // create time), so this is a genuine delta, not a first-observation shortcut.
    assert!(!before.schedule.as_ref().unwrap().runs.is_empty());
    let packs = after.schedule.as_ref().unwrap().runs["full-delete-blobs"][0]
        .delete_unreferenced_packs_stats()
        .expect("deleteUnreferencedPacksStats");
    assert_eq!(packs.deleted_pack_count, 6);
    assert_eq!(packs.deleted_total_size, CAPTURED_FULL_RECLAIMED);

    assert_eq!(
        reclaimed_bytes_since(&before, &after),
        Some(CAPTURED_FULL_RECLAIMED)
    );
    // Nothing new happened between identical observations.
    assert_eq!(reclaimed_bytes_since(&after, &after), None);
    // The `snapshot-gc` figure is present in the capture and deliberately
    // excluded: it marks contents deleted, it frees no storage.
    let gc_marked =
        after.schedule.as_ref().unwrap().runs["snapshot-gc"][0].extra[0].data["deletedContentSize"]
            .as_i64()
            .expect("snapshotGCStats.deletedContentSize");
    assert_eq!(gc_marked, 6_000_529);
    assert_ne!(
        reclaimed_bytes_since(&before, &after),
        Some(CAPTURED_FULL_RECLAIMED + gc_marked),
        "snapshot-gc must never inflate the reclaimed figure"
    );
}

/// kopia PREPENDS each run and truncates the history to 50 entries per task, so
/// at saturation `len(after) == len(before)` and any index- or length-based diff
/// silently reports nothing. The delta must key on `start`.
#[test]
fn saturated_fifty_entry_history_still_finds_the_new_run() {
    fn hist(starts: &[i64], bytes: i64) -> MaintenanceInfo {
        let runs: Vec<MaintenanceRun> = starts
            .iter()
            .map(|m| MaintenanceRun {
                start: Some(
                    chrono::DateTime::parse_from_rfc3339(&format!("2026-06-01T20:{m:02}:00Z"))
                        .unwrap()
                        .into(),
                ),
                end: None,
                success: true,
                error: String::new(),
                extra: vec![MaintenanceRunExtra {
                    kind: "deleteUnreferencedPacksStats".into(),
                    data: serde_json::json!({"deletedTotalSize": bytes}),
                }],
            })
            .collect();
        let mut info: MaintenanceInfo = serde_json::from_str(
            r#"{"quick":{"enabled":true,"interval":1},"full":{"enabled":true,"interval":1},
                "schedule":{"runs":{}}}"#,
        )
        .unwrap();
        info.schedule
            .as_mut()
            .unwrap()
            .runs
            .insert("full-delete-blobs".into(), runs);
        info
    }

    // 50 runs at minutes 0..50 (kopia's cap), newest first, each reporting 1 KiB.
    let older: Vec<i64> = (0..50).rev().collect();
    let before = hist(&older, 1024);
    // The new run is PREPENDED and the oldest entry drops off: same length.
    let mut newer = vec![50];
    newer.extend((1..50).rev());
    let after = hist(&newer, 1024);
    assert_eq!(
        after.schedule.as_ref().unwrap().runs["full-delete-blobs"].len(),
        before.schedule.as_ref().unwrap().runs["full-delete-blobs"].len(),
        "the premise: a saturated history does not grow"
    );
    // Exactly ONE new run, so exactly one run's worth of bytes.
    assert_eq!(reclaimed_bytes_since(&before, &after), Some(1024));
}

/// A quick run on an EPOCH-enabled repository — the kind #458 is about — runs
/// only `compact-single-epoch` + `advance-epoch` (`runQuickMaintenance`
/// short-circuits), neither of which deletes a blob. `None` is the honest
/// answer; writing `0` would claim we measured nothing reclaimed.
#[test]
fn quick_epoch_run_reclaims_nothing_measurable() {
    let before: MaintenanceInfo = serde_json::from_str(MAINTENANCE_INFO_BEFORE_FULL).unwrap();
    let mut after = before.clone();
    let sched = after.schedule.as_mut().unwrap();
    for task in ["compact-single-epoch", "advance-epoch"] {
        let run = MaintenanceRun {
            start: Some(
                chrono::DateTime::parse_from_rfc3339("2036-01-01T00:00:00Z")
                    .unwrap()
                    .into(),
            ),
            success: true,
            ..Default::default()
        };
        sched
            .runs
            .entry(task.to_string())
            .or_default()
            .insert(0, run);
    }
    assert_eq!(reclaimed_bytes_since(&before, &after), None);
}

/// `Some(0)` and `None` are different answers and must stay different: a
/// counted task that ran and freed nothing is a MEASUREMENT of zero.
#[test]
fn measured_zero_is_not_unknown() {
    let before: MaintenanceInfo = serde_json::from_str(
        r#"{"quick":{"enabled":true,"interval":1},"full":{"enabled":true,"interval":1},
            "schedule":{"runs":{}}}"#,
    )
    .unwrap();
    let mut after = before.clone();
    after.schedule.as_mut().unwrap().runs.insert(
        "quick-delete-blobs".into(),
        vec![MaintenanceRun {
            start: Some(
                chrono::DateTime::parse_from_rfc3339("2026-06-01T20:00:00Z")
                    .unwrap()
                    .into(),
            ),
            success: true,
            extra: vec![MaintenanceRunExtra {
                kind: "deleteUnreferencedPacksStats".into(),
                data: serde_json::json!({"deletedPackCount": 0, "deletedTotalSize": 0}),
            }],
            ..Default::default()
        }],
    );
    assert_eq!(reclaimed_bytes_since(&before, &after), Some(0));
    assert_eq!(reclaimed_bytes_since(&before, &before), None);
}
