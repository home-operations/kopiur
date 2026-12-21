//! #887: a catalog scan skips a discovered row the apiserver refuses (any 4xx),
//! including the 422s `io::apply` now reports as `ChildRejected`.

use super::super::materialize::entry_rejection_code;
use super::*;

#[test]
fn a_rejected_row_is_skipped_whether_kube_or_child_rejected() {
    let rejected = crate::io::child_apply_error(
        "Snapshot",
        "apps",
        "row",
        kopiur_testkit::api_error(422, "Invalid", "metadata.name: Invalid value"),
    );
    assert!(matches!(rejected, Error::ChildRejected { .. }));
    assert_eq!(entry_rejection_code(&rejected), Some(422));
    let forbidden = Error::Kube(kopiur_testkit::api_error(403, "Forbidden", "no"));
    assert_eq!(entry_rejection_code(&forbidden), Some(403));
}

#[test]
fn an_outage_or_a_non_api_error_wedges_the_scan_as_before() {
    let outage = Error::Kube(kopiur_testkit::api_error(503, "ServiceUnavailable", "down"));
    assert_eq!(entry_rejection_code(&outage), None);
    assert_eq!(entry_rejection_code(&Error::Invariant("x".into())), None);
}
