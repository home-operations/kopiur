//! Mass-deletion protection M1: the `SnapshotDeleteBatch` anchor gate and
//! its log-only reporter.

use super::*;

// --- mass-deletion protection M1: SnapshotDeleteBatch ---

#[test]
fn anchor_self_heal_gate_requires_start_time() {
    // The data-loss fix: a path (or path+identity) alone is not enough to
    // authorize a delete-path self-heal — only a start_time-bearing
    // anchor may attempt re-resolution.
    assert!(!anchor_self_heal_allowed(&anchor_without_start_time(
        "/pvc/db"
    )));
    assert!(!anchor_self_heal_allowed(&SnapshotAnchor::default()));
    assert!(anchor_self_heal_allowed(&anchor_with_start_time(
        "/pvc/db",
        "2026-06-19T05:54:19Z"
    )));
}

#[test]
fn snapshot_delete_batch_selects_the_log_only_reporter() {
    let batch = Operation::SnapshotDeleteBatch(SnapshotDeleteBatchOp { items: vec![] });
    assert!(wants_log_only_reporter(&batch));
}

#[test]
fn other_operations_do_not_select_the_log_only_reporter() {
    let delete = Operation::SnapshotDelete(SnapshotDeleteOp {
        snapshot_id: "id".into(),
        anchor: SnapshotAnchor::default(),
    });
    assert!(!wants_log_only_reporter(&delete));
}
