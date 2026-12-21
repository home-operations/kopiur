//! #887: a scheduled Snapshot of a long-named schedule/policy carries bounded
//! label values, and the schedule's history reads the same value back.

use super::*;

#[test]
fn a_scheduled_child_of_long_names_carries_valid_labels() {
    let schedule = "s".repeat(100);
    let policy = "p".repeat(100);
    let labels = scheduled_backup_labels(&schedule, &policy);
    for (k, v) in &labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    assert_eq!(
        labels[crate::consts::SCHEDULE_LABEL],
        kopiur_api::naming::label_value(&schedule)
    );
    assert_eq!(
        labels[crate::consts::CONFIG_LABEL],
        kopiur_api::naming::label_value(&policy)
    );
}

#[test]
fn a_scheduled_child_of_short_names_is_byte_identical() {
    let labels = scheduled_backup_labels("nightly", "pg");
    assert_eq!(labels[crate::consts::SCHEDULE_LABEL], "nightly");
    assert_eq!(labels[crate::consts::CONFIG_LABEL], "pg");
    assert_eq!(labels[ORIGIN_LABEL], "scheduled");
}
