//! #887: a long `SnapshotPolicy` name renders valid verify-Job label values,
//! and the single-flight selector reads back what the writer stamped.

use super::*;

#[test]
fn a_100_char_policy_name_renders_valid_verify_label_values() {
    let name = "p".repeat(100);
    let m6 = member_tag("/pvc/data-a");
    let r6 = crate::naming::repo_tag6("Repository/backups/nas");
    let labels = verify_job_labels(&name, Some(m6.as_str()), Some(r6.clone()));
    for (k, v) in &labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    let stamped = &labels[VERIFY_INSTANCE_LABEL];
    for repo6 in [None, Some(r6.as_str())] {
        let selector = verify_flight_selector(&name, repo6);
        assert!(
            selector.contains(&format!("{VERIFY_INSTANCE_LABEL}={stamped}")),
            "{selector}"
        );
    }
}

#[test]
fn a_short_policy_name_keeps_its_verify_labels_byte_identical() {
    let labels = verify_job_labels("pg", None, None);
    assert_eq!(
        labels,
        BTreeMap::from([
            (COMPONENT_LABEL.to_string(), VERIFY_COMPONENT.to_string()),
            (VERIFY_INSTANCE_LABEL.to_string(), "pg".to_string()),
        ])
    );
}
