//! #892: verify Jobs are labelled into a per-repository verify pool, and a
//! cell refused by the cap queues on the jittered pool cadence.

use super::*;

use std::time::Duration;

use kopiur_api::consts::VERIFY_POOL_LABEL;

pub(super) fn target<'a>(
    rref: &'a kopiur_api::common::RepositoryRef,
    repo: &'a ResolvedRepository,
    repo_key: Option<String>,
    member_tag: Option<&'a str>,
) -> VerifyTarget<'a> {
    VerifyTarget {
        rref,
        repo,
        repo_key,
        last_verified: None,
        has_successful: true,
        source_path: None,
        member_tag,
    }
}

pub(super) fn named_repo(name: &str) -> ResolvedRepository {
    let mut repo = sample_repo();
    repo.owner_ref.name = name.into();
    repo
}

/// Every verify Job carries the verify-pool label, valued by the RESOLVED
/// repository's identity, whatever else it carries.
#[test]
fn every_verify_job_is_labelled_into_its_repository_verify_pool() {
    let repo = named_repo("nas");
    let spec_ref = rref("Repository", None, "nas");
    let expected =
        kopiur_api::naming::label_value(&crate::naming::repo_label(&repo.repository_ref()));
    for (repo_key, member) in [
        (None, None),
        (Some("Repository/ns/nas".to_string()), None),
        (None, Some("abcdef123456")),
    ] {
        let labels = verify_job_labels("p", &target(&spec_ref, &repo, repo_key, member));
        assert_eq!(labels.get(VERIFY_POOL_LABEL), Some(&expected), "{labels:?}");
        // The pre-#892 labels are unchanged.
        assert_eq!(
            labels.get(VERIFY_INSTANCE_LABEL).map(String::as_str),
            Some("p")
        );
        assert_eq!(
            labels.get(COMPONENT_LABEL).map(String::as_str),
            Some(VERIFY_COMPONENT)
        );
    }
}

/// The pool key comes from the resolved repository alone, so a spec ref
/// written without a namespace, a policy in another namespace, and a
/// Central-site Job all count against ONE cap.
#[test]
fn the_verify_pool_key_is_one_value_per_repository() {
    let repo = named_repo("nas");
    let bare = rref("Repository", None, "nas");
    let explicit = rref("Repository", Some("ns"), "nas");
    let a = verify_job_labels("p", &target(&bare, &repo, None, None));
    let b = verify_job_labels("q", &target(&explicit, &repo, None, None));
    assert_eq!(a.get(VERIFY_POOL_LABEL), b.get(VERIFY_POOL_LABEL));

    let mut central = named_repo("nas");
    central.execution = kopiur_api::ExecutionMode::Central;
    assert_eq!(verify_pool_key(&central), verify_pool_key(&repo));

    // A different repository, or the same name as the other kind, is a
    // different pool.
    assert_ne!(
        verify_pool_key(&named_repo("offsite")),
        verify_pool_key(&repo)
    );
    let mut cluster = named_repo("nas");
    cluster.kind = kopiur_api::common::RepositoryKind::ClusterRepository;
    cluster.repo_namespace = None;
    assert_ne!(verify_pool_key(&cluster), verify_pool_key(&repo));
    // And it is a valid label value.
    assert!(verify_pool_key(&repo).len() <= 63);
}

/// A queued cell re-polls on the jittered 30-60s pool cadence, keeps the
/// deep hold while a deep drill waits, and reports the counts it was refused
/// at.
#[test]
fn a_queued_cell_requeues_on_the_jittered_pool_cadence() {
    let cap = std::num::NonZeroUsize::new(4).unwrap();
    let quick = queued_result("apps", "p", VerifyTierKind::Quick, 4, cap);
    let rq = quick.requeue.expect("a queued cell requeues");
    assert!(
        rq >= Duration::from_secs(30) && rq < Duration::from_secs(60),
        "{rq:?}"
    );
    assert_eq!(
        rq,
        crate::pool::pool_wait_requeue("SnapshotPolicy", Some("apps"), "p")
    );
    assert!(!quick.deep_active);
    assert_eq!(quick.outcome, VerifyCellOutcome::Queued { live: 4, cap });

    let deep = queued_result("apps", "p", VerifyTierKind::Deep, 4, cap);
    assert!(deep.deep_active, "a queued deep drill keeps the deep hold");
}

// --- the gate inside verify_step, against a hermetic apiserver -----------

pub(super) type Seen = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// GET of the slot's Job → 404; the namespaced single-flight LIST → empty;
/// the cluster-wide verify-pool LIST → `pool_jobs`. Records `"METHOD path"`.
pub(super) fn verify_apiserver(seen: Seen, pool_jobs: Vec<Job>) -> kube::Client {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    let svc = tower::service_fn(move |req: Request<Body>| {
        let seen = seen.clone();
        let pool_jobs = pool_jobs.clone();
        async move {
            let path = req.uri().path().to_string();
            seen.lock()
                .expect("log")
                .push(format!("{} {path}", req.method()));
            let list = |items: Vec<Job>| {
                serde_json::json!({
                    "apiVersion": "batch/v1", "kind": "JobList", "metadata": {}, "items": items,
                })
            };
            let (status, body) = if path == "/apis/batch/v1/jobs" {
                (StatusCode::OK, list(pool_jobs))
            } else if path == "/apis/batch/v1/namespaces/ns/jobs" {
                (StatusCode::OK, list(Vec::new()))
            } else {
                (
                    StatusCode::NOT_FOUND,
                    serde_json::json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "reason": "NotFound", "code": 404, "message": "not found",
                    }),
                )
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string().into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "ns")
}

pub(super) fn live_verify_job(name: &str, namespace: &str, pool: &str) -> Job {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": {
                VERIFY_POOL_LABEL: pool,
                crate::consts::MANAGED_BY_LABEL: crate::consts::MANAGED_BY_VALUE,
            },
        },
        "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
    }))
    .expect("job")
}

/// A due quick verify on a repository whose verify cap (1) is already taken
/// by ANOTHER policy's live verify Job queues: no Job is created, and the
/// cell reports `Queued` on the jittered requeue.
#[tokio::test]
async fn a_due_verify_queues_behind_another_policys_live_verify() {
    let mut repo = named_repo("nas");
    repo.concurrency = Some(kopiur_api::common::ConcurrencySpec {
        max_concurrent_verify_jobs: Some(1),
        ..Default::default()
    });
    let pool = verify_pool_key(&repo);
    let seen: Seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = crate::context::Context::test_context(verify_apiserver(
        seen.clone(),
        vec![live_verify_job("other-vfy-q-1", "media", &pool)],
    ));
    let policy = policy_json(serde_json::json!({
        "repository": { "name": "nas" },
        "sources": [{ "pvc": { "name": "data" } }],
        "verification": { "quick": { "schedule": { "cron": "0 3 * * *" } } },
    }));
    let spec_ref = rref("Repository", None, "nas");
    let out = verify_step(
        &policy,
        &ctx,
        &target(&spec_ref, &repo, None, None),
        "ns",
        false,
        false,
    )
    .await
    .expect("step");
    assert_eq!(
        out.outcome,
        VerifyCellOutcome::Queued {
            live: 1,
            cap: std::num::NonZeroUsize::new(1).unwrap()
        },
        "{out:?}"
    );
    assert_eq!(
        out.requeue,
        Some(crate::pool::pool_wait_requeue(
            "SnapshotPolicy",
            Some("ns"),
            "pg"
        ))
    );
    let calls = seen.lock().unwrap().clone();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("POST") || c.starts_with("PATCH")),
        "a queued cell must create nothing: {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "GET /apis/batch/v1/jobs"),
        "the gate LISTs the verify pool cluster-wide: {calls:?}"
    );
}

/// The verify queue ranks a CELL, so its key must not change while the cell
/// waits. It is built from no slot and no tier at all (so a new slot or a
/// quick → deep change cannot produce a new key, #892 fix round), while every
/// Job-name dimension that names a DIFFERENT cell changes it.
#[test]
fn the_verify_cell_key_names_the_cell_not_the_slot() {
    let key = verify_cell_key("ns", "pg", Some("abc123"), Some("m00000000001"));
    assert_eq!(key, "ns/pg|abc123|m00000000001");
    assert_eq!(verify_cell_key("ns", "pg", None, None), "ns/pg|-|-");
    for other in [
        verify_cell_key("other-ns", "pg", Some("abc123"), Some("m00000000001")),
        verify_cell_key("ns", "pg2", Some("abc123"), Some("m00000000001")),
        verify_cell_key("ns", "pg", Some("def456"), Some("m00000000001")),
        verify_cell_key("ns", "pg", None, Some("m00000000001")),
        verify_cell_key("ns", "pg", Some("abc123"), Some("m00000000002")),
        verify_cell_key("ns", "pg", Some("abc123"), None),
    ] {
        assert_ne!(other, key);
    }
}
