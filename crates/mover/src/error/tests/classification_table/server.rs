//! The leaves of a run through a kopia server ([`ServerRunError`]).

use super::*;

/// Every kopia-server leaf with the class kopia's own refusal would have had.
pub(super) fn server_leaves() -> Vec<(fn() -> ServerRunError, KopiaErrorClass)> {
    vec![
        (
            || ServerRunError::OperationNeedsStorage {
                operation: "Maintenance",
            },
            KopiaErrorClass::UnsupportedOnServer,
        ),
        (
            || ServerRunError::SettingNeedsStorage {
                setting: "throttle",
            },
            KopiaErrorClass::UnsupportedOnServer,
        ),
        (
            || ServerRunError::ReadOnlyRepository {
                operation: "Snapshot",
            },
            KopiaErrorClass::Unknown,
        ),
        (
            || ServerRunError::CaBundleInvalid(CaBundleError::Missing),
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            || ServerRunError::CaFileNotInEnvironment {
                file: "/x".into(),
                found: None,
            },
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            || ServerRunError::CaFileWrite {
                file: "/x".into(),
                source: io(),
            },
            KopiaErrorClass::Unknown,
        ),
        (
            || ServerRunError::DeletesRefused {
                refused: 1,
                hidden: 0,
                failed: 0,
                total: 2,
            },
            KopiaErrorClass::ServerAccessDenied,
        ),
    ]
}

/// A person acts on each of these, so each says what to do.
#[test]
fn every_server_refusal_says_how_to_fix_it() {
    for (mk, _) in server_leaves() {
        let message = mk().to_string();
        assert_eq!(kopiur_api::message_shape_issue(&message), None, "{message}");
        assert!(message.contains(" Fix: "), "{message}");
    }
}
