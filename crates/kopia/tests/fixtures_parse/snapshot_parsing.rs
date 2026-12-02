//! Parsing captured `snapshot create` / `snapshot list` output, incl.
//! cache hits and incomplete manifests (#477).

use super::*;

#[test]
fn parse_snapshot_create() {
    let r: SnapshotCreateResult = serde_json::from_str(SNAPSHOT_CREATE).unwrap();
    assert_eq!(r.id, "edf6ef74ec18dffc79e26907e0c3c7fc");
    assert_eq!(r.source.user_name, "root");
    assert_eq!(r.source.host, "desktop-8emkv7q");
    assert_eq!(r.source.path, "/tmp/claude-0/tmp.Zz62PJwR0o");
    assert_eq!(
        r.source.identity(),
        "root@desktop-8emkv7q:/tmp/claude-0/tmp.Zz62PJwR0o"
    );
    // Stats come from rootEntry.summ on the create result.
    assert_eq!(r.total_bytes(), 12);
    assert_eq!(r.file_count(), 2);
    assert_eq!(r.error_count(), 0);
    assert!(r.end_time >= r.start_time);
}

#[test]
fn parse_snapshot_list() {
    let entries: Vec<SnapshotListEntry> = serde_json::from_str(SNAPSHOT_LIST).unwrap();
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.id, "edf6ef74ec18dffc79e26907e0c3c7fc");
    assert_eq!(e.source.path, "/tmp/claude-0/tmp.Zz62PJwR0o");
    // The `stats` block on list entries.
    assert_eq!(e.stats.total_size, 12);
    assert_eq!(e.stats.file_count, 2);
    assert_eq!(e.stats.non_cached_files, 2);
    assert_eq!(e.stats.cached_files, 0);
    assert_eq!(e.stats.dir_count, 2);
    assert_eq!(e.stats.error_count, 0);
    // GFS retention reasons.
    assert!(e.retention_reason.contains(&"latest-1".to_string()));
    assert!(e.retention_reason.contains(&"daily-1".to_string()));
}

#[test]
fn a_fully_cached_manifest_still_counts_every_file_in_the_snapshot() {
    // #646: kopia only bumps `fileCount` for files it hashed in full. A
    // snapshot of an unchanged source is 100% cache hits, so its manifest says
    // `fileCount: 0` — reading that as "files in the snapshot" made the quick
    // verify's `stats.files > 0` fail forever on a perfectly healthy repo.
    let entries: Vec<SnapshotListEntry> = serde_json::from_str(SNAPSHOT_LIST_CACHE_HIT).unwrap();
    let [first, second] = entries.as_slice() else {
        panic!("fixture holds exactly two manifests");
    };
    // The trap, pinned so a future reader sees why the raw field is wrong.
    assert_eq!(first.stats.file_count, 2);
    assert_eq!(
        second.stats.file_count, 0,
        "kopia's fileCount excludes cached files"
    );
    assert_eq!(second.stats.cached_files, 2);
    // The fix: both manifests hold the same two files.
    assert_eq!(first.files_in_snapshot(), 2);
    assert_eq!(second.files_in_snapshot(), 2);
}

#[test]
fn files_in_snapshot_falls_back_to_hashed_plus_cached_without_a_root_summary() {
    // A list entry slimmed of its `rootEntry` (the mover's bootstrap catalog
    // does this) still reports the true total: hashed + cached.
    let entry = |file_count: u64, cached: u64| -> SnapshotListEntry {
        let mut e: SnapshotListEntry = serde_json::from_value(serde_json::json!({
            "id": "k1",
            "source": {"host": "h", "userName": "u", "path": "/p"},
            "startTime": "2026-06-02T03:13:59Z",
            "endTime": "2026-06-02T03:14:00Z",
        }))
        .unwrap();
        e.stats.file_count = file_count;
        e.stats.cached_files = cached;
        e
    };
    assert_eq!(entry(0, 7).files_in_snapshot(), 7, "100% cache hit");
    assert_eq!(entry(3, 4).files_in_snapshot(), 7, "mixed");
    assert_eq!(entry(0, 0).files_in_snapshot(), 0, "genuinely empty");
    assert_eq!(
        entry(u64::MAX, 1).files_in_snapshot(),
        u64::MAX,
        "saturates, never wraps to a small count"
    );
}

#[test]
fn snapshot_list_json_carries_incomplete_manifests() {
    let entries: Vec<SnapshotListEntry> = serde_json::from_str(SNAPSHOT_LIST_INCOMPLETE).unwrap();
    assert_eq!(
        entries.len(),
        2,
        "JSON mode lists the incomplete manifest too"
    );
    let complete = entries
        .iter()
        .find(|e| e.source.path.ends_with("/src"))
        .unwrap();
    let canceled = entries
        .iter()
        .find(|e| e.source.path.ends_with("/src4"))
        .unwrap();
    assert_eq!(complete.incomplete_reason(), None);
    assert_eq!(canceled.incomplete_reason(), Some("canceled"));
    let summ = canceled
        .root_entry
        .as_ref()
        .and_then(|r| r.summary.as_ref())
        .unwrap();
    assert_eq!(summ.incomplete.as_deref(), Some("canceled"));
}

/// The issue #477 shape: a periodic checkpoint left by an interrupted upload.
/// Either marker alone (top-level or `rootEntry.summ`) is enough, and an empty
/// string is kopia's "complete" (`omitempty`), never a reason.
#[test]
fn incomplete_reason_reads_either_marker() {
    let base: serde_json::Value =
        serde_json::from_str::<Vec<serde_json::Value>>(SNAPSHOT_LIST).unwrap()[0].clone();
    let with = |patch: &dyn Fn(&mut serde_json::Value)| {
        let mut v = base.clone();
        patch(&mut v);
        serde_json::from_value::<SnapshotListEntry>(v).unwrap()
    };
    let top = with(&|v| v["incomplete"] = "checkpoint".into());
    assert_eq!(top.incomplete_reason(), Some("checkpoint"));
    let summ_only = with(&|v| v["rootEntry"]["summ"]["incomplete"] = "checkpoint".into());
    assert_eq!(summ_only.incomplete_reason(), Some("checkpoint"));
    let empty = with(&|v| v["incomplete"] = "".into());
    assert_eq!(empty.incomplete_reason(), None);
}
