//! #887: a long repository name renders a valid owner label on its
//! bootstrap/discovery Job.

use crate::repository::bootstrap::launch_job::bootstrap_job_labels;

#[test]
fn a_100_char_repository_name_renders_a_valid_owner_label() {
    let name = "n".repeat(100);
    for key in [
        "kopiur.home-operations.com/repository",
        "kopiur.home-operations.com/cluster-repository",
    ] {
        let labels = bootstrap_job_labels(key, &name);
        let v = &labels[key];
        assert!(v.len() <= 63, "{key}={v} is {} chars", v.len());
        assert_eq!(*v, kopiur_api::naming::label_value(&name));
    }
}

#[test]
fn a_short_repository_name_keeps_its_owner_label_byte_identical() {
    let labels = bootstrap_job_labels("kopiur.home-operations.com/repository", "nas");
    assert_eq!(labels["kopiur.home-operations.com/repository"], "nas");
}
