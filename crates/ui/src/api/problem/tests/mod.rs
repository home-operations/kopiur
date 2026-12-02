use super::*;
use axum::body::to_bytes;
use kube::core::Status;

use crate::auth::csrf::CsrfError;
use crate::auth::identity::AuthError;
use crate::auth::impersonate::{ClientBuildError, IdentityHeaderKind, InvalidIdentityHeader};

async fn parse(api: ApiError) -> (StatusCode, axum::http::HeaderMap, Problem) {
    let response = api.into_response();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("problem body");
    (
        status,
        headers,
        serde_json::from_slice(&bytes).expect("problem+json"),
    )
}

/// One `OpsError` per `OpsErrorKind`, built through an exhaustive `match` so
/// a new kind cannot be added without this test being updated.
fn sample(kind: OpsErrorKind) -> OpsError {
    match kind {
        OpsErrorKind::Forbidden => OpsError::Forbidden {
            verb: "list",
            resource: "snapshots",
            scope: " in namespace prod".to_string(),
            source: Box::new(kube::Error::Api(
                Status::failure(
                    "snapshots.kopiur.home-operations.com is forbidden: User \"alice\" \
                         cannot list resource",
                    "Forbidden",
                )
                .with_code(403)
                .boxed(),
            )),
        },
        OpsErrorKind::NotFound => OpsError::NotFound {
            kind: "Repository",
            plural: "repositories",
            name: "backups".to_string(),
            scope: " in namespace prod".to_string(),
            scope_flag: " -n prod".to_string(),
        },
        OpsErrorKind::KindNotInstalled => OpsError::KindNotInstalled {
            kind: "Repository",
            source: Box::new(kube::Error::Api(
                Status::failure("could not find the requested resource", "NotFound")
                    .with_code(404)
                    .boxed(),
            )),
        },
        OpsErrorKind::Admission => OpsError::AdmissionDenied {
            message: "admission webhook \"vsnapshot.kopiur\" denied the request: \
                          policyRef is immutable"
                .to_string(),
        },
        OpsErrorKind::Invalid => OpsError::InvalidPath {
            path: "../etc/passwd".to_string(),
            reason: "it escapes the snapshot root".to_string(),
        },
        OpsErrorKind::Conflict => OpsError::RepoOutsideSessionNamespace {
            repo: "Repository/store".to_string(),
            repo_namespace: "backups".to_string(),
            session_namespace: "prod".to_string(),
        },
        OpsErrorKind::Timeout => OpsError::WaitTimeout {
            what: "Snapshot prod/nightly-1".to_string(),
            after: "5m".to_string(),
            hint: "watch it with kubectl kopiur snapshots list".to_string(),
        },
        OpsErrorKind::Upstream => OpsError::SessionExec {
            what: "listing the snapshot root".to_string(),
            stderr: "connection reset".to_string(),
        },
        OpsErrorKind::Internal => OpsError::UnexpectedKopiaOutput {
            what: "the directory listing".to_string(),
            detail: "kopia printed no JSON".to_string(),
        },
    }
}

const EVERY_KIND: &[OpsErrorKind] = &[
    OpsErrorKind::Forbidden,
    OpsErrorKind::NotFound,
    OpsErrorKind::KindNotInstalled,
    OpsErrorKind::Admission,
    OpsErrorKind::Invalid,
    OpsErrorKind::Conflict,
    OpsErrorKind::Timeout,
    OpsErrorKind::Upstream,
    OpsErrorKind::Internal,
];

mod auth_and_csrf;
mod ops_errors;
mod wire_response;
