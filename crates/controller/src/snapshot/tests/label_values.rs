//! #887: a backup/pin mover Job of a policy named over 63 characters carries
//! the bounded config label, never the raw name.

use super::*;

#[test]
fn a_100_char_policys_run_labels_are_valid() {
    let long = "p".repeat(100);
    let mut policy = sample_policy();
    policy.metadata.name = Some(long.clone());
    let labels = crate::snapshot::build::run_labels(&policy, kopiur_api::Origin::Manual);
    for (k, v) in &labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    assert_eq!(
        labels[crate::consts::CONFIG_LABEL],
        kopiur_api::naming::label_value(&long)
    );
}
