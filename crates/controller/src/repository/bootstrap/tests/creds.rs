//! The launch's credential step: per-kind behaviour, and its ORDER relative to
//! the mover identity (arbiter verdict CTL-C-1).

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kube::ResourceExt;
use serde_json::json;

use kopiur_api::backend::{Backend, FilesystemBackend};
use kopiur_api::{ClusterRepository, Repository};

use crate::context::Context;
use crate::error::Error;
use crate::repository::bootstrap::BootstrapScope;
use crate::repository::bootstrap::launch_creds::{creds_then_identity, launch_credentials};
use crate::repository::shared::{CredsStep, RepoObject};
use crate::repository::tests::fixtures::{self, Log};

fn backend() -> Backend {
    Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    })
}

fn owner<R: RepoObject>(
    repo: &R,
) -> k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
    crate::io::owner_ref_for(repo, R::KIND_STR).expect("owner ref")
}

/// Run `creds_then_identity` for `repo` against a mock apiserver answering
/// `respond`; returns the outcome's error (if any) and the request log.
async fn run<R: RepoObject>(
    repo: &R,
    job_ns: &str,
    respond: impl Fn(&str, &str) -> (StatusCode, serde_json::Value) + Send + Sync + 'static,
    identity_too: bool,
) -> (Option<Error>, Log) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let client = fixtures::recording_client(log.clone(), respond);
    let ctx = Context::test_context(client.clone());
    let api = repo.api(&client);
    let backend = backend();
    let name = repo.name_any();
    let s = BootstrapScope {
        ctx: &ctx,
        repo,
        name: &name,
        job_ns,
        api: &api,
        backend: &backend,
    };
    let owner = owner(repo);
    let err = if identity_too {
        creds_then_identity(s, &owner, None).await.err()
    } else {
        launch_credentials(s, &owner).await.err()
    };
    (err, log)
}

/// With the credential Secret missing, NEITHER kind issues a ServiceAccount or
/// RoleBinding request: the credential step fails first. (The namespaced
/// `Repository` used to mint its mover SA + RoleBinding before failing.)
#[tokio::test]
async fn creds_step_runs_before_mover_identity_for_both_kinds() {
    async fn assert_no_identity<R: RepoObject>(repo: &R, job_ns: &str) {
        let (err, log) = run(repo, job_ns, |_, _| fixtures::not_found(), true).await;
        assert!(
            matches!(err, Some(Error::MissingDependency(_))),
            "{}: a missing Secret is a MissingDependency, got {err:?}",
            R::KIND_STR
        );
        let lines = fixtures::lines(&log);
        assert!(
            lines.iter().any(|l| l.contains("/secrets/pw")),
            "{}: the credential step ran: {lines:?}",
            R::KIND_STR
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("serviceaccounts") || l.contains("rolebindings")),
            "{}: no mover identity may be minted before the credential check: {lines:?}",
            R::KIND_STR
        );
    }
    assert_no_identity::<Repository>(&fixtures::namespaced(json!({}), json!({})), "billing").await;
    assert_no_identity::<ClusterRepository>(
        &fixtures::cluster(json!({}), json!({})),
        "kopia-system",
    )
    .await;
}

/// The namespaced step resolves AND reaps stale `<name>-bootstrap-creds-N`
/// copies in its own namespace; the cluster step only checks presence in the
/// Job namespace.
#[tokio::test]
async fn creds_step_per_kind() {
    assert_eq!(Repository::CREDS_STEP, CredsStep::ResolveAndReapPrefix);
    assert_eq!(ClusterRepository::CREDS_STEP, CredsStep::PresenceOnly);

    // Every Secret exists (a bare object answers every GET), every list is empty.
    let present = |method: &str, path: &str| {
        let body = if method == "GET" && !path.ends_with("/secrets") {
            json!({
                "apiVersion": "v1", "kind": "Secret",
                "metadata": { "name": path.rsplit('/').next().unwrap_or_default(), "resourceVersion": "9" }
            })
        } else {
            json!({ "apiVersion": "v1", "kind": "List", "items": [], "metadata": {} })
        };
        (StatusCode::OK, body)
    };

    let (err, log) = run(
        &fixtures::namespaced(json!({}), json!({})),
        "billing",
        present,
        false,
    )
    .await;
    assert!(err.is_none(), "{err:?}");
    let ns_lines = fixtures::lines(&log);
    assert!(
        ns_lines.iter().any(|l| l.contains("nas-bootstrap")),
        "the namespaced step reaps its bootstrap-prefix copies: {ns_lines:?}"
    );

    let (err, log) = run(
        &fixtures::cluster(json!({}), json!({})),
        "kopia-system",
        present,
        false,
    )
    .await;
    assert!(err.is_none(), "{err:?}");
    let cluster_lines = fixtures::lines(&log);
    assert!(
        !cluster_lines.iter().any(|l| l.contains("-bootstrap")),
        "the cluster step reaps nothing: {cluster_lines:?}"
    );
    assert!(
        cluster_lines
            .iter()
            .all(|l| l.starts_with("GET /api/v1/namespaces/kopia-system/secrets/")),
        "the cluster step is a presence check in the Job namespace only: {cluster_lines:?}"
    );
}
