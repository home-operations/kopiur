//! `OpsError::PolicyInvalid` (X-2): what/why and always a `Fix:`.

use super::*;

#[test]
fn policy_invalid_always_ends_in_a_fix() {
    let with_fix = OpsError::PolicyInvalid {
        policy: "p".into(),
        namespace: "ns".into(),
        source: Box::new(kopiur_api::error::ValidationError::InvalidFieldValue {
            field: "f".into(),
            reason: "bad. Fix: do X".into(),
        }),
    }
    .to_string();
    assert_eq!(
        with_fix,
        "SnapshotPolicy p in namespace ns cannot be run: invalid value for f: bad. Fix: do X"
    );
    let bare = OpsError::PolicyInvalid {
        policy: "p".into(),
        namespace: "ns".into(),
        source: Box::new(kopiur_api::error::ValidationError::InvalidFieldValue {
            field: "f".into(),
            reason: "bad".into(),
        }),
    }
    .to_string();
    assert!(
        bare.starts_with(
            "SnapshotPolicy p in namespace ns cannot be run: invalid value for f: bad. Fix: "
        ),
        "{bare}"
    );
    assert_eq!(bare.matches("Fix: ").count(), 1, "{bare}");
}
