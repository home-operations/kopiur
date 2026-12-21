//! #887: every label value the maintenance Job carries fits 63 characters, and
//! the single-flight selector reads back exactly what the writer stamped.

use super::*;

#[test]
fn a_100_char_maintenance_name_renders_valid_label_values() {
    let name = "m".repeat(100);
    let labels = maintenance_job_labels(&name);
    for (k, v) in &labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    // The selector the reconciler lists by matches the stamped value.
    let stamped = &labels[crate::consts::MAINTENANCE_INSTANCE_LABEL];
    let selector = maintenance_job_selector(&name);
    assert!(
        selector.ends_with(&format!(
            "{}={stamped}",
            crate::consts::MAINTENANCE_INSTANCE_LABEL
        )),
        "{selector}"
    );
}

#[test]
fn a_short_maintenance_name_keeps_its_label_byte_identical() {
    let labels = maintenance_job_labels("nas-primary");
    assert_eq!(
        labels[crate::consts::MAINTENANCE_INSTANCE_LABEL],
        "nas-primary"
    );
}
