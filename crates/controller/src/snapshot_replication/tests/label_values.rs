//! #887: a long `SnapshotReplication` name renders valid Job label values, and
//! the single-flight selector reads back what the writer stamped.

use super::*;
use crate::metrics::ReplicationKind;
use crate::replication_run::job_selector;

#[test]
fn a_100_char_snapshot_replication_name_renders_valid_label_values() {
    let name = "s".repeat(100);
    let labels = snapshot_replication_job_labels(&name);
    for (k, v) in &labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    let key = crate::consts::SNAPSHOT_REPLICATION_INSTANCE_LABEL;
    let stamped = &labels[key];
    let selector = job_selector(ReplicationKind::Snapshot, &name);
    assert!(
        selector.ends_with(&format!("{key}={stamped}")),
        "{selector}"
    );
}

#[test]
fn a_short_snapshot_replication_name_keeps_its_label_byte_identical() {
    assert_eq!(
        snapshot_replication_job_labels("to-r2")
            [crate::consts::SNAPSHOT_REPLICATION_INSTANCE_LABEL],
        "to-r2"
    );
}
