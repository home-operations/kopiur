//! #887: an apiserver REJECTION of an object the operator built is structural.
//! Before, a 422 on the restore mover Job was a plain `Kube` error, classed
//! transient, and retried every ~47s forever with `Stalled=False`.

use super::*;
use crate::io::child_apply_error;
use kopiur_testkit::api_error;

fn rejected(code: u16, reason: &str) -> Error {
    child_apply_error(
        "Job",
        "kopiur-system",
        "restore-primary-to-r2-copy-708106a99fb1e68b-88a67726-20261221120000",
        api_error(
            code,
            reason,
            "metadata.labels: Invalid value: must be no more than 63 characters",
        ),
    )
}

#[test]
fn a_422_invalid_apply_is_child_rejected_and_structural() {
    let err = rejected(422, "Invalid");
    assert!(matches!(err, Error::ChildRejected { .. }), "{err:?}");
    assert_eq!(err.class(), ErrorClass::Structural);
    // The apiserver answered: the Warning Event is worth publishing.
    assert!(!err.event_publish_futile());
}

#[test]
fn a_413_apply_is_child_rejected_and_structural() {
    let err = rejected(413, "RequestEntityTooLarge");
    assert!(matches!(err, Error::ChildRejected { .. }), "{err:?}");
    assert_eq!(err.class(), ErrorClass::Structural);
}

#[test]
fn other_apiserver_answers_stay_transient_kube_errors() {
    for (code, reason) in [
        (400, "BadRequest"),
        (403, "Forbidden"),
        (409, "Conflict"),
        (429, "TooManyRequests"),
        (500, "InternalError"),
        (503, "ServiceUnavailable"),
        // A 422 that is not `Invalid` is not a statement about our object.
        (422, "SomethingElse"),
    ] {
        let err = rejected(code, reason);
        assert!(matches!(err, Error::Kube(_)), "{code} {reason}: {err:?}");
        assert_eq!(err.class(), ErrorClass::Transient, "{code} {reason}");
    }
}

#[test]
fn the_child_rejected_message_says_what_why_and_fix() {
    let msg = rejected(422, "Invalid").to_string();
    assert!(
        msg.contains("Job `kopiur-system/restore-primary-to-r2-copy-"),
        "{msg}"
    );
    assert!(
        msg.contains("63 characters"),
        "the apiserver's reason is kept: {msg}"
    );
    assert!(msg.contains("Retrying cannot help"), "{msg}");
    assert!(msg.contains("Fix:"), "{msg}");
    // The source chain stays inspectable.
    let err = rejected(422, "Invalid");
    assert!(std::error::Error::source(&err).is_some());
}

#[test]
fn child_rejected_reads_its_api_code() {
    assert_eq!(rejected(422, "Invalid").api_code(), Some(422));
    assert_eq!(rejected(403, "Forbidden").api_code(), Some(403));
    assert_eq!(Error::Invariant("x".into()).api_code(), None);
}
