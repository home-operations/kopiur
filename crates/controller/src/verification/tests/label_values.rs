//! #887: a long `SnapshotPolicy` name renders valid verify-Job label values,
//! and the single-flight selector reads back what the writer stamped.

use super::*;

use kopiur_api::consts::VERIFY_POOL_LABEL;

use super::verify_cap::{named_repo, target};

#[test]
fn a_100_char_policy_name_renders_valid_verify_label_values() {
    let name = "p".repeat(100);
    let m6 = member_tag("/pvc/data-a");
    let repo_key = "Repository/backups/nas";
    let r6 = crate::naming::repo_tag6(repo_key);
    // A repository name past the 63-char label limit too, so the verify-pool
    // value is exercised as well.
    let repo = named_repo(&"r".repeat(100));
    let spec_ref = rref("Repository", None, "nas");
    let labels = verify_job_labels(
        &name,
        &target(
            &spec_ref,
            &repo,
            Some(repo_key.to_string()),
            Some(m6.as_str()),
        ),
    );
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
    let repo = named_repo("nas");
    let spec_ref = rref("Repository", None, "nas");
    let labels = verify_job_labels("pg", &target(&spec_ref, &repo, None, None));
    assert_eq!(
        labels,
        BTreeMap::from([
            (COMPONENT_LABEL.to_string(), VERIFY_COMPONENT.to_string()),
            (VERIFY_INSTANCE_LABEL.to_string(), "pg".to_string()),
            // #892: every verify Job joins its repository's verify pool.
            (VERIFY_POOL_LABEL.to_string(), verify_pool_key(&repo)),
        ])
    );
}
