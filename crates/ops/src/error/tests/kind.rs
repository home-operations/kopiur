//! [`OpsError::kind`] classification.

use super::*;

/// One representative variant per [`OpsErrorKind`], so a status-code mapping
/// built on `kind()` can be trusted. `kind()` itself is an exhaustive `match`,
/// so a new variant cannot compile without picking a class.
#[test]
fn kind_classifies_one_representative_of_every_class() {
    let cases: Vec<(OpsError, OpsErrorKind)> = vec![
        (
            OpsError::Forbidden {
                verb: "patch",
                resource: "snapshots",
                scope: String::new(),
                source: Box::new(api_err(403)),
            },
            OpsErrorKind::Forbidden,
        ),
        (
            OpsError::PathNotFound {
                path: "sub/x".into(),
            },
            OpsErrorKind::NotFound,
        ),
        (
            OpsError::KindNotInstalled {
                kind: "Snapshot",
                source: Box::new(api_err(404)),
            },
            OpsErrorKind::KindNotInstalled,
        ),
        (
            OpsError::AdmissionDenied {
                message: "denied".into(),
            },
            OpsErrorKind::Admission,
        ),
        (
            OpsError::AmbiguousTarget {
                what: "2 match".into(),
                candidates: "a, b".into(),
            },
            OpsErrorKind::Conflict,
        ),
        (
            OpsError::InvalidPath {
                path: "..".into(),
                reason: "escapes the root".into(),
            },
            OpsErrorKind::Invalid,
        ),
        (
            OpsError::WaitTimeout {
                what: "Snapshot db-1".into(),
                after: "30m".into(),
                hint: "watch it".into(),
            },
            OpsErrorKind::Timeout,
        ),
        (
            OpsError::Api {
                verb: "list",
                resource: "snapshots",
                scope: String::new(),
                source: Box::new(api_err(500)),
            },
            OpsErrorKind::Upstream,
        ),
        (
            OpsError::Serialization {
                what: "a Snapshot",
                source: std::io::Error::other("bad").into(),
            },
            OpsErrorKind::Internal,
        ),
    ];
    for (err, want) in cases {
        assert_eq!(err.kind(), want, "{err}");
    }
}
