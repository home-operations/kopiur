//! #892 final review: the verify step's spawn path against a hermetic
//! apiserver — the pre-flight runs before the slot is taken, and an admitted
//! cell's queue place follows how its apply ended.

use super::verify_cap::{Seen, live_verify_job, named_repo, target};
use super::*;

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kopiur_api::common::ConcurrencySpec;

use crate::error::Error;

/// The namespace whose credential Secret does not exist.
const BROKEN_NS: &str = "ns";
/// A namespace whose credential Secret does.
const HEALTHY_NS: &str = "ok";

/// What the hermetic apiserver answers, changeable between polls.
#[derive(Clone)]
struct Apiserver {
    seen: Seen,
    /// The cluster-wide verify-pool LIST.
    pool_jobs: Arc<Mutex<Vec<Job>>>,
    /// The status a verify Job's apply (PATCH) is answered with.
    job_apply: Arc<Mutex<u16>>,
}

impl Apiserver {
    fn new(pool_jobs: Vec<Job>) -> Self {
        Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            pool_jobs: Arc::new(Mutex::new(pool_jobs)),
            job_apply: Arc::new(Mutex::new(200)),
        }
    }

    /// Secret `s` exists everywhere but in [`BROKEN_NS`]; the slot's own Job
    /// never exists; the single-flight LIST is empty.
    fn client(&self) -> kube::Client {
        let this = self.clone();
        kopiur_testkit::routed_client("ns", move |req| {
            this.seen
                .lock()
                .expect("log")
                .push(format!("{} {}", req.method, req.path));
            let status = |code: u16, reason: &str| {
                (
                    StatusCode::from_u16(code).expect("status"),
                    serde_json::json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "reason": reason, "code": code, "message": reason,
                    }),
                )
            };
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/apis/batch/v1/jobs") => (
                    StatusCode::OK,
                    kopiur_testkit::job_list_body(&this.pool_jobs.lock().expect("pool")),
                ),
                ("GET", path) if path.ends_with("/jobs") => {
                    (StatusCode::OK, kopiur_testkit::job_list_body::<Job>(&[]))
                }
                ("GET", path) if path.contains("/secrets/") => {
                    if path.starts_with(&format!("/api/v1/namespaces/{BROKEN_NS}/")) {
                        status(404, "NotFound")
                    } else {
                        (
                            StatusCode::OK,
                            serde_json::json!({
                                "apiVersion": "v1", "kind": "Secret",
                                "metadata": { "name": "s", "namespace": HEALTHY_NS },
                            }),
                        )
                    }
                }
                ("PATCH", path) if path.contains("/jobs/") => {
                    match *this.job_apply.lock().expect("apply") {
                        200 => (StatusCode::OK, req.body.clone()),
                        403 => status(403, "Forbidden"),
                        code => status(code, "InternalError"),
                    }
                }
                ("PATCH", _) => (StatusCode::OK, req.body.clone()),
                _ => status(404, "NotFound"),
            }
        })
    }

    fn calls(&self) -> Vec<String> {
        self.seen.lock().expect("log").clone()
    }
}

fn capped_repo() -> ResolvedRepository {
    let mut repo = named_repo("nas");
    repo.concurrency = Some(ConcurrencySpec {
        max_concurrent_verify_jobs: Some(1),
        ..Default::default()
    });
    repo
}

/// An every-minute quick-verify policy `namespace/pg` with a UID (the Job's
/// owner reference needs one).
fn cell_policy(namespace: &str) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": namespace, "uid": format!("uid-{namespace}") },
        "spec": {
            "repository": { "name": "nas", "namespace": "ns" },
            "sources": [{ "pvc": { "name": "data" } }],
            "verification": { "quick": { "schedule": { "cron": "* * * * *" } } },
        },
    }))
    .expect("typed SnapshotPolicy")
}

fn at(unix: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(unix, 0).unwrap()
}

/// One poll of `namespace/pg`'s cell at `now`.
async fn poll(
    ctx: &crate::context::Context,
    repo: &ResolvedRepository,
    namespace: &str,
    now: DateTime<Utc>,
) -> Result<VerifyStepResult> {
    let spec_ref = rref("Repository", Some("ns"), "nas");
    verify_step_at(
        &cell_policy(namespace),
        ctx,
        &target(&spec_ref, repo, None, None),
        namespace,
        false,
        false,
        now,
    )
    .await
}

fn waiting(ctx: &crate::context::Context, repo: &ResolvedRepository) -> Vec<String> {
    ctx.verify_admissions
        .waiting_cells_for_test(&verify_pool_key(repo))
}

fn cell(namespace: &str) -> String {
    verify_cell_key(namespace, "pg", None, None)
}

/// F1: a cell whose credential Secret is missing fails its pre-flight on
/// every poll. It must never take the slot or a queue place: the repository's
/// other cell, due no earlier and ranked BEHIND it by cell key, is admitted
/// and spawns. Before the fix the broken cell was admitted, failed, and was
/// put back at the head of the queue on every poll, and the healthy cell
/// reported `Queued` forever.
#[tokio::test]
async fn a_cell_whose_preflight_fails_cannot_hold_the_queue() {
    let api = Apiserver::new(vec![]);
    let ctx = crate::context::Context::test_context(api.client());
    let repo = capped_repo();
    let now = at(1_800_000_000);
    for _ in 0..3 {
        let err = poll(&ctx, &repo, BROKEN_NS, now)
            .await
            .expect_err("the credential Secret is missing");
        assert!(
            matches!(err, Error::MissingDependency(_)),
            "the pre-flight error is returned as is: {err:?}"
        );
        assert!(waiting(&ctx, &repo).is_empty(), "no queue place is kept");
    }
    assert!(
        !api.calls().iter().any(|c| c == "GET /apis/batch/v1/jobs"),
        "the pre-flight fails before the cell asks for a slot: {:?}",
        api.calls()
    );

    let out = poll(&ctx, &repo, HEALTHY_NS, now).await.expect("step");
    assert_eq!(
        out.outcome,
        VerifyCellOutcome::Spawned,
        "the healthy cell is not queued behind the broken one: {out:?}"
    );
    assert!(
        api.calls()
            .iter()
            .any(|c| c.starts_with("PATCH /apis/batch/v1/namespaces/ok/jobs/pg-vfy-q-")),
        "{:?}",
        api.calls()
    );
}

/// A cell that queued while its pre-flight still passed, and whose pre-flight
/// then starts failing, gives its place up at once rather than ranking ahead
/// of the healthy cells until the waiter TTL.
#[tokio::test]
async fn a_queued_cell_whose_preflight_starts_failing_withdraws() {
    let repo = capped_repo();
    let api = Apiserver::new(vec![live_verify_job(
        "other-vfy-q-1",
        "media",
        &verify_pool_key(&repo),
    )]);
    let ctx = crate::context::Context::test_context(api.client());
    let now = at(1_800_000_000);
    let queued = poll(&ctx, &repo, HEALTHY_NS, now).await.expect("step");
    assert!(
        matches!(queued.outcome, VerifyCellOutcome::Queued { .. }),
        "{queued:?}"
    );
    assert_eq!(waiting(&ctx, &repo), [cell(HEALTHY_NS)]);

    // The same cell fails its pre-flight on the next poll: a policy without
    // a UID cannot own a Job.
    let spec_ref = rref("Repository", Some("ns"), "nas");
    let mut policy = cell_policy(HEALTHY_NS);
    policy.metadata.uid = None;
    let err = verify_step_at(
        &policy,
        &ctx,
        &target(&spec_ref, &repo, None, None),
        HEALTHY_NS,
        false,
        false,
        now,
    )
    .await
    .expect_err("a policy without a UID cannot own a Job");
    assert!(matches!(err, Error::Invariant(_)), "{err:?}");
    assert!(waiting(&ctx, &repo).is_empty(), "the place is given up");
}

/// T3: a queued cell, the other policy's Job finishes, and the SAME cell
/// polls again: it is admitted, its Job is applied, and its queue place is
/// spent.
#[tokio::test]
async fn a_queued_cell_spawns_once_the_slot_frees() {
    let repo = capped_repo();
    let api = Apiserver::new(vec![live_verify_job(
        "other-vfy-q-1",
        "media",
        &verify_pool_key(&repo),
    )]);
    let ctx = crate::context::Context::test_context(api.client());
    let queued = poll(&ctx, &repo, HEALTHY_NS, at(1_800_000_000))
        .await
        .expect("step");
    assert!(
        matches!(queued.outcome, VerifyCellOutcome::Queued { live: 1, .. }),
        "{queued:?}"
    );
    assert!(
        !api.calls()
            .iter()
            .any(|c| c.contains("/jobs/pg-vfy-") && c.starts_with("PATCH")),
        "a queued cell applies no Job: {:?}",
        api.calls()
    );

    api.pool_jobs.lock().unwrap().clear();
    let out = poll(&ctx, &repo, HEALTHY_NS, at(1_800_000_040))
        .await
        .expect("step");
    assert_eq!(out.outcome, VerifyCellOutcome::Spawned, "{out:?}");
    assert!(
        api.calls()
            .iter()
            .any(|c| c.starts_with("PATCH /apis/batch/v1/namespaces/ok/jobs/pg-vfy-q-")),
        "{:?}",
        api.calls()
    );
    assert!(waiting(&ctx, &repo).is_empty(), "the queue place is spent");
}

/// A second healthy namespace, whose cell key sorts after [`HEALTHY_NS`]'s.
const LATER_NS: &str = "zz";

/// T3 / F1(b): an apply the apiserver answers 500 keeps the cell's place,
/// with the due slot it FIRST queued for: a cell that queued later is still
/// behind it afterwards, though by then its own due slot is the older one.
#[tokio::test]
async fn a_transient_apply_failure_keeps_the_original_queue_place() {
    let repo = capped_repo();
    let api = Apiserver::new(vec![live_verify_job(
        "other-vfy-q-1",
        "media",
        &verify_pool_key(&repo),
    )]);
    let ctx = crate::context::Context::test_context(api.client());
    // `ok` queues for slot 0; `zz` queues a minute later for slot 1.
    for (namespace, now) in [(HEALTHY_NS, 1_800_000_000), (LATER_NS, 1_800_000_060)] {
        let out = poll(&ctx, &repo, namespace, at(now)).await.expect("step");
        assert!(
            matches!(out.outcome, VerifyCellOutcome::Queued { .. }),
            "{out:?}"
        );
    }
    // The slot frees; `ok` polls two minutes on (now due for slot 2) and its
    // apply fails with a 500.
    api.pool_jobs.lock().unwrap().clear();
    *api.job_apply.lock().unwrap() = 500;
    let err = poll(&ctx, &repo, HEALTHY_NS, at(1_800_000_120))
        .await
        .expect_err("the apply failed");
    assert_eq!(err.api_code(), Some(500), "{err:?}");
    assert_eq!(
        waiting(&ctx, &repo),
        [cell(HEALTHY_NS), cell(LATER_NS)],
        "the place is put back"
    );
    // `zz` (first due slot 1) is still behind `ok` (first due slot 0, though
    // it last asked for slot 2).
    *api.job_apply.lock().unwrap() = 200;
    let out = poll(&ctx, &repo, LATER_NS, at(1_800_000_125))
        .await
        .expect("step");
    assert!(
        matches!(out.outcome, VerifyCellOutcome::Queued { live: 0, .. }),
        "the earlier cell keeps its place: {out:?}"
    );
}

/// F1(b): an apply the apiserver refuses for good (403) sends the cell to the
/// back of the queue, so the next cell is admitted instead of waiting behind
/// a cell that fails the same way on every poll. (`zz` sorts and is due no
/// earlier than `ok`: only the forfeit puts it ahead.)
#[tokio::test]
async fn a_permanent_apply_failure_forfeits_the_queue_place() {
    let repo = capped_repo();
    let api = Apiserver::new(vec![]);
    let ctx = crate::context::Context::test_context(api.client());
    *api.job_apply.lock().unwrap() = 403;
    let now = at(1_800_000_000);
    for _ in 0..3 {
        let err = poll(&ctx, &repo, HEALTHY_NS, now)
            .await
            .expect_err("the apply is forbidden");
        assert_eq!(err.api_code(), Some(403), "{err:?}");
        assert_eq!(
            waiting(&ctx, &repo),
            [cell(HEALTHY_NS)],
            "it stays queued, but at the back"
        );
    }
    *api.job_apply.lock().unwrap() = 200;
    let out = poll(&ctx, &repo, LATER_NS, now).await.expect("step");
    assert_eq!(out.outcome, VerifyCellOutcome::Spawned, "{out:?}");
}

/// Nothing but reading happens here, so `mode: ReadOnly` keeps no snapshot from being
/// verified. Not behind a kopia server either, where Kopiur itself refuses what writes.
#[tokio::test]
async fn a_read_only_server_repository_is_still_verified() {
    let mut repo = crate::test_fixtures::server_repo("PerPolicy");
    repo.mode = kopiur_api::common::RepositoryMode::ReadOnly;
    repo.repo_namespace = Some(HEALTHY_NS.into());
    let api = Apiserver::new(vec![]);
    let ctx = crate::context::Context::test_context(api.client());
    poll(&ctx, &repo, HEALTHY_NS, at(1_800_000_000))
        .await
        .expect("the run starts");
    let calls = api.calls();
    let started = calls
        .iter()
        .any(|c| c.starts_with("PATCH ") && c.contains("/jobs/"));
    assert!(started, "{calls:?}");
}

/// The policy would lend a Secret of its own namespace to somebody else's server.
#[tokio::test]
async fn a_server_repository_of_another_namespace_is_not_verified() {
    let repo = crate::test_fixtures::server_repo("PerPolicy");
    let api = Apiserver::new(vec![]);
    let ctx = crate::context::Context::test_context(api.client());
    let err = poll(&ctx, &repo, HEALTHY_NS, at(1_800_000_000))
        .await
        .expect_err("refused");
    assert!(matches!(err, Error::ServerRepositoryRefused(_)), "{err:?}");
}
