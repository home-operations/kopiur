//! Joining a repository's session: this snapshot's own credential plan is
//! checked first, and a self-managed snapshot reuses the running session.

use super::*;

use std::sync::{Arc, Mutex};

use http::{Method, StatusCode};
use kopiur_api::backend::{Backend, S3Backend};
use kopiur_api::common::{Encryption, SecretKeyRef};

use crate::browse::resolve::{SessionProjection, session_creds};
use crate::testutil::{RequestLog, mock_client};

const NS: &str = "vaultwarden";

/// A context whose client points at nothing: any apiserver call is a
/// connection error, so a refusal returned instead was decided before one.
fn unreachable_ctx() -> OpsCtx {
    let config = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
    ctx_with(kube::Client::try_from(config).unwrap())
}

fn ctx_with(client: kube::Client) -> OpsCtx {
    OpsCtx {
        client,
        namespace: NS.into(),
        scope: crate::ctx::Scope::Namespace(NS.into()),
        field_manager: "test".into(),
    }
}

/// A snapshot in `vaultwarden` of ClusterRepository `rustfs`, whose Secret
/// lives in `kopiur`, with the given projection gates.
fn target(snapshot: &str, projection: SessionProjection) -> BrowseTarget {
    BrowseTarget {
        snapshot: snapshot.into(),
        namespace: NS.into(),
        session_namespace: NS.into(),
        kopia_snapshot_id: "kdead".into(),
        repo: RepoHandle {
            kind: RepositoryKind::ClusterRepository,
            name: "rustfs".into(),
            uid: "u1".into(),
            namespace: None,
            execution: kopiur_api::ExecutionMode::InNamespace,
            backend: Backend::S3(S3Backend {
                bucket: "b".into(),
                prefix: None,
                endpoint: None,
                region: None,
                auth: None,
                tls: None,
            }),
            encryption: Encryption {
                password_secret_ref: SecretKeyRef {
                    name: "creds".into(),
                    key: None,
                    namespace: Some("kopiur".into()),
                },
            },
            mover_defaults: None,
        },
        ca_bundle_pem: None,
        projection,
    }
}

async fn ensure(ctx: &OpsCtx, target: &BrowseTarget) -> Result<ExecSession, OpsError> {
    ExecSession::ensure(
        ctx,
        target,
        Duration::from_secs(60),
        &MoverImageSource::Fixed("mover".into()),
        &TracingProgress,
    )
    .await
}

#[tokio::test]
async fn joining_a_session_checks_this_snapshots_gates_too() {
    // Sessions are shared per repository, so a second snapshot may find one
    // already running. Its own refusal must still be checked, before any
    // apiserver call. A snapshot whose run opted in, of a ClusterRepository
    // that does not allow it, is refused.
    let opted_in = target(
        "opted-in",
        SessionProjection {
            allowed: false,
            opted_in: true,
        },
    );
    let err = ensure(&unreachable_ctx(), &opted_in)
        .await
        .err()
        .expect("an opted-in snapshot the owner does not allow must be refused");
    assert!(
        matches!(err, OpsError::CredsOutsideSessionNamespace { .. }),
        "refused before touching the apiserver, got: {err}"
    );
}

/// #893: a snapshot whose run did not opt in is self-managed, not refused: it
/// joins the repository's running session (started by any snapshot), reusing
/// that Job rather than creating one.
#[tokio::test]
async fn a_self_managed_snapshot_joins_the_running_session() {
    let joiner = target("never-opted-in", SessionProjection::default());
    assert_eq!(
        session_creds(&joiner, "any-job").unwrap(),
        vec![SessionCreds::SelfManaged {
            name: "creds".into(),
            source_namespace: Some("kopiur".into()),
        }],
        "the plan loads the user's own Secret"
    );

    let job_name = session_job_name(RepositoryKind::ClusterRepository, None, "rustfs");
    let job = serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": job_name,
            "namespace": NS,
            "uid": "job-uid",
            "labels": session_labels(RepositoryKind::ClusterRepository, "rustfs"),
        },
        "spec": { "template": { "spec": { "containers": [] } } }
    });
    let pod = serde_json::json!({
        "metadata": {
            "name": "session-pod",
            "namespace": NS,
            "ownerReferences": [{
                "apiVersion": "batch/v1", "kind": "Job",
                "name": job_name, "uid": "job-uid", "controller": true
            }]
        },
        "status": {
            "phase": "Running",
            "conditions": [{ "type": "Ready", "status": "True" }]
        }
    });
    let log: RequestLog = Arc::new(Mutex::new(Vec::new()));
    let job_path = format!("/namespaces/{NS}/jobs/{job_name}");
    let client = mock_client(log.clone(), move |method, path| {
        let list = |kind: &str, api: &str, item: &serde_json::Value| {
            serde_json::json!({
                "apiVersion": api, "kind": kind, "metadata": {}, "items": [item]
            })
        };
        match (method, path) {
            (&Method::GET, p) if p.ends_with(&job_path) => (StatusCode::OK, job.clone()),
            (&Method::GET, p) if p.ends_with("/jobs") => {
                (StatusCode::OK, list("JobList", "batch/v1", &job))
            }
            (&Method::GET, p) if p.ends_with("/pods") => {
                (StatusCode::OK, list("PodList", "v1", &pod))
            }
            // Anything else (a create, a delete) is not a reuse.
            _ => crate::testutil::forbidden_status("unexpected request in a reuse"),
        }
    });

    let session = ensure(&ctx_with(client), &joiner)
        .await
        .expect("a self-managed snapshot joins the running session");
    assert_eq!(session.job_name, job_name, "the existing Job is reused");
    assert_eq!(session.pod, "session-pod");
    assert_eq!(session.namespace, NS);
    let log = log.lock().unwrap();
    assert!(
        log.iter().all(|l| l.starts_with("GET ")),
        "reusing a session creates and deletes nothing: {log:?}"
    );
}
