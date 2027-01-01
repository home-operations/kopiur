//! #892 final review: one failing cell of the verify grid must not stop the
//! other cells, nor skip the pass's `VerificationQueued` bookkeeping.

use super::super::readiness::PolicyRepoTarget;
use super::super::verify_queue::VerifyQueueState;
use super::super::verify_schedule::{VerifySteps, run_verify_steps};
use super::*;

use http::StatusCode;
use k8s_openapi::api::batch::v1::Job;
use kopiur_api::consts::VERIFY_POOL_LABEL;

/// A filesystem `Repository` `ns/<name>` with a verify cap of 1, whose
/// password lives in Secret `secret`.
fn repo(name: &str, secret: &str) -> crate::io::ResolvedRepository {
    use kopiur_api::backend::{Backend, FilesystemBackend};
    use kopiur_api::common::{ConcurrencySpec, Encryption, RepositoryKind, SecretKeyRef};
    crate::io::ResolvedRepository {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        mover_defaults: None,
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: secret.into(),
                namespace: None,
                key: None,
            },
        }),
        kind: RepositoryKind::Repository,
        repo_namespace: Some("ns".into()),
        identity_defaults: None,
        schedule_defaults: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        credential_projection_allowed: false,
        owner_ref: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
            name: name.into(),
            ..Default::default()
        },
        deletion_protection: None,
        concurrency: Some(ConcurrencySpec {
            max_concurrent_verify_jobs: Some(1),
            ..Default::default()
        }),
        mass_deletion_ack: None,
        execution: kopiur_api::ExecutionMode::InNamespace,
        catalog: None,
        ca_bundle_pem: None,
        unique_id: None,
        refused: None,
    }
}

fn target(name: &str, secret: &str) -> PolicyRepoTarget {
    PolicyRepoTarget {
        rref: serde_json::from_value(serde_json::json!({ "kind": "Repository", "name": name }))
            .expect("ref"),
        repo: repo(name, secret),
        resolved: Default::default(),
    }
}

/// Secret `missing` is absent; every other Secret exists. The slot's Job
/// never exists, the single-flight LIST is empty, and the cluster-wide
/// verify-pool LIST holds one live Job of another policy (so a healthy cell
/// queues behind the cap of 1).
fn apiserver() -> kube::Client {
    let pool = kopiur_api::naming::label_value(&crate::naming::repo_label(
        &repo("nas", "s").repository_ref(),
    ));
    kopiur_testkit::routed_client("ns", move |req| {
        let other: Job = serde_json::from_value(serde_json::json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": {
                "name": "other-vfy-q-1", "namespace": "media",
                "labels": {
                    VERIFY_POOL_LABEL: pool,
                    crate::consts::MANAGED_BY_LABEL: crate::consts::MANAGED_BY_VALUE,
                },
            },
            "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
        }))
        .expect("job");
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/apis/batch/v1/jobs") => {
                (StatusCode::OK, kopiur_testkit::job_list_body(&[other]))
            }
            ("GET", path) if path.ends_with("/jobs") => {
                (StatusCode::OK, kopiur_testkit::job_list_body::<Job>(&[]))
            }
            ("GET", path) if path.contains("/secrets/") && !path.ends_with("/missing") => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "v1", "kind": "Secret",
                    "metadata": { "name": "s", "namespace": "ns" },
                }),
            ),
            ("PATCH", _) => (StatusCode::OK, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    })
}

/// The first repository's cell fails its pre-flight (its credential Secret is
/// missing). The second repository's cell must still be stepped (it queues
/// behind the full verify cap), the outcome must carry BOTH the queue state
/// and the error, so the reconciler can record the one and return the other.
/// Before the fix the grid `?`-returned at the first cell: the second was
/// never stepped and `VerificationQueued` was never recorded or healed.
#[tokio::test]
async fn a_failing_cell_does_not_stop_the_grid_or_hide_the_queue_state() {
    let ctx = crate::context::Context::test_context(apiserver());
    let policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "ns", "uid": "pg-uid" },
        "spec": {
            "repository": { "name": "nas" },
            "sources": [{ "pvc": { "name": "data" } }],
            "verification": { "quick": { "schedule": { "cron": "* * * * *" } } },
        },
    }))
    .expect("policy");
    let (broken, healthy) = (target("broken", "missing"), target("nas", "s"));
    let members = [crate::verification::VerifyMember {
        source_path: None,
        member_tag: None,
    }];
    let out = run_verify_steps(
        &policy,
        &ctx,
        "ns",
        &VerifySteps {
            ready: &[&broken, &healthy],
            folded: None,
            members: &members,
            backups: &[],
            has_successful_snapshot: true,
        },
    )
    .await;
    assert!(
        matches!(out.error, Some(Error::MissingDependency(_))),
        "the failing cell's error is carried, not swallowed: {:?}",
        out.error
    );
    let VerifyQueueState::Queued(on) = &out.queue else {
        panic!("the second repository's cell was stepped and queues: {out:?}");
    };
    assert_eq!((on.repo.as_str(), on.live), ("ns/nas", 1), "{on:?}");
    assert!(out.requeue.is_some(), "the queued cell asked for a re-poll");
}
