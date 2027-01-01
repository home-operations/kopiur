//! Messages about recorded identities, newer than the flat enum's table.

use crate::error::IdentityError;

#[test]
fn each_message_says_what_is_wrong_and_how_to_fix_it() {
    for (err, parts) in [
        (
            IdentityError::RecordedNamesWouldChange {
                consumers: vec!["billing/pg".into()],
            },
            [
                "spec.backend.kopiaServer (snapshotIdentity or login)",
                "billing/pg",
                "Fix: undo the change, or add annotation \
                 kopiur.home-operations.com/allow-identity-change",
            ],
        ),
        (
            IdentityError::RecordedNamesDifferBetweenRepositories {
                old: "Repository/billing/nas".into(),
                new: "Repository/billing/shared".into(),
            },
            [
                "from repository Repository/billing/nas to Repository/billing/shared",
                "snapshotIdentity or login",
                "Fix: add annotation kopiur.home-operations.com/allow-identity-change",
            ],
        ),
        (
            IdentityError::PolicySourcePathMissing {
                identity: "pg@billing".into(),
            },
            [
                "pg@billing",
                "no source path",
                "Fix: give the SnapshotPolicy a source",
            ],
        ),
        (
            IdentityError::RecordedPathMissing {
                identity: "kopiur@cluster-a".into(),
            },
            [
                "kopiur@cluster-a",
                "snapshotIdentity: Login",
                "Fix: set spec.source.identity.sourcePath",
            ],
        ),
    ] {
        let message = err.to_string();
        for part in parts {
            assert!(message.contains(part), "{part:?} not in {message:?}");
        }
    }
}
