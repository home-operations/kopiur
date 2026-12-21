//! #887: a long `RepositoryReplication` name renders valid Job label values,
//! and the single-flight selector reads back what the writer stamped.

use super::*;
use crate::metrics::ReplicationKind;
use crate::replication_run::job_selector;

#[test]
fn a_100_char_replication_name_renders_valid_label_values() {
    let name = "r".repeat(100);
    let labels = replication_job_labels(&name);
    for (k, v) in &labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    let stamped = &labels[crate::consts::REPLICATION_INSTANCE_LABEL];
    let selector = job_selector(ReplicationKind::Repository, &name);
    assert!(
        selector.ends_with(&format!(
            "{}={stamped}",
            crate::consts::REPLICATION_INSTANCE_LABEL
        )),
        "{selector}"
    );
}

#[test]
fn a_short_replication_name_keeps_its_label_byte_identical() {
    assert_eq!(
        replication_job_labels("offsite")[crate::consts::REPLICATION_INSTANCE_LABEL],
        "offsite"
    );
}
