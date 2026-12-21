use super::*;

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};

// --- #892: the per-repository verify cap and its oldest-due queue ----------

pub(super) fn cap(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

/// A due slot `minutes` past a fixed epoch, so "older" reads as "smaller".
pub(super) fn due(minutes: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + minutes * 60, 0).unwrap()
}

pub(super) fn req<'a>(
    pool_key: &'a str,
    cell_key: &'a str,
    job_key: &'a str,
    due: DateTime<Utc>,
) -> VerifyRequest<'a> {
    VerifyRequest {
        pool_key,
        cell_key,
        job_key,
        due,
    }
}

pub(super) fn is_admitted(v: &VerifyVerdict) -> bool {
    matches!(v, VerifyVerdict::Admit(_))
}

/// The cap holds while N verify Jobs are live: the (N+1)th due verify queues
/// and reports the live count it was judged against.
#[test]
fn the_cap_holds_while_n_verifies_are_live() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let live = observed(2, 0, &["ns/a", "ns/b"]);
    let v = ledger.admit(&req(POOL_A, "ns/c", "ns/c", due(0)), &live, cap(2), now);
    assert!(
        matches!(v, VerifyVerdict::Queue { live: 2, ahead: 0 }),
        "{v:?}"
    );
    // A raised cap admits the same cell.
    let v = ledger.admit(&req(POOL_A, "ns/c", "ns/c", due(0)), &live, cap(3), now);
    assert!(is_admitted(&v), "{v:?}");
}

/// When a running verify finishes, the next LIST shows a free slot and the
/// queued cell is admitted on its next poll.
#[test]
fn a_freed_slot_admits_the_next_waiter() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    let v = ledger.admit(
        &req(POOL_A, "ns/next", "ns/next", due(5)),
        &full,
        cap(1),
        now,
    );
    assert!(matches!(v, VerifyVerdict::Queue { .. }), "{v:?}");
    // The running Job went terminal: the LIST still SEES it, but it no longer
    // occupies a slot.
    let freed = observed(0, 0, &["ns/running"]);
    let later = now + Duration::from_secs(40);
    let v = ledger.admit(
        &req(POOL_A, "ns/next", "ns/next", due(5)),
        &freed,
        cap(1),
        later,
    );
    assert!(is_admitted(&v), "{v:?}");
}

/// The LIST-then-create race the ledger closes: two cells LIST an empty pool
/// at once. The first admission's reservation queues the second until the
/// guard drops.
#[test]
fn concurrent_admissions_against_one_repository_admit_up_to_the_cap() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let VerifyVerdict::Admit(first) =
        ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &empty(), cap(1), now)
    else {
        panic!("the first admission must pass");
    };
    let second = ledger.admit(&req(POOL_A, "ns/b", "ns/b", due(1)), &empty(), cap(1), now);
    assert!(
        matches!(second, VerifyVerdict::Queue { live: 1, .. }),
        "{second:?}"
    );
    // Another repository's verify cap is its own.
    assert!(is_admitted(&ledger.admit(
        &req(POOL_B, "ns/c", "ns/c", due(2)),
        &empty(),
        cap(1),
        now
    )));
    first.created(); // the Job was created: the slot is the LIST's to count now
    assert!(is_admitted(&ledger.admit(
        &req(POOL_A, "ns/b", "ns/b", due(1)),
        &empty(),
        cap(1),
        now
    )));
}

/// Two reconciles of the SAME cell derive the same Job name. A reservation
/// never counts against its own Job, so the second falls through to the
/// idempotent apply instead of queueing behind itself.
#[test]
fn a_reservation_never_queues_its_own_job() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let _first = ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &empty(), cap(1), now);
    assert!(is_admitted(&ledger.admit(
        &req(POOL_A, "ns/a", "ns/a", due(0)),
        &empty(),
        cap(1),
        now
    )));
}

/// Oldest due slot first: with one slot free, a cell due LATER queues behind
/// a registered waiter due EARLIER, even when it polls first; the earlier one
/// is admitted on its own poll.
#[test]
fn a_free_slot_goes_to_the_oldest_due_waiter() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    // Both cells are due while the pool is full; both register.
    let old = ledger.admit(&req(POOL_A, "ns/old", "ns/old", due(0)), &full, cap(1), t0);
    let new = ledger.admit(&req(POOL_A, "ns/new", "ns/new", due(10)), &full, cap(1), t0);
    assert!(
        matches!(old, VerifyVerdict::Queue { ahead: 0, .. }),
        "{old:?}"
    );
    assert!(
        matches!(new, VerifyVerdict::Queue { ahead: 1, .. }),
        "{new:?}"
    );

    // The slot frees. The NEWER cell happens to poll first: it must not take
    // the slot from the older one.
    let freed = observed(0, 0, &["ns/running"]);
    let t1 = t0 + Duration::from_secs(35);
    let v = ledger.admit(
        &req(POOL_A, "ns/new", "ns/new", due(10)),
        &freed,
        cap(1),
        t1,
    );
    assert!(
        matches!(v, VerifyVerdict::Queue { live: 0, ahead: 1 }),
        "{v:?}"
    );
    let t2 = t1 + Duration::from_secs(10);
    let VerifyVerdict::Admit(guard) =
        ledger.admit(&req(POOL_A, "ns/old", "ns/old", due(0)), &freed, cap(1), t2)
    else {
        panic!("the oldest waiter takes the free slot");
    };
    // While the old cell's reservation stands, the pool is full again.
    let v = ledger.admit(
        &req(POOL_A, "ns/new", "ns/new", due(10)),
        &freed,
        cap(1),
        t2,
    );
    assert!(matches!(v, VerifyVerdict::Queue { live: 1, .. }), "{v:?}");
    // Its Job appears (live, seen): the reservation is spent, the count holds.
    guard.created();
    let running_old = observed(1, 0, &["ns/running", "ns/old"]);
    let v = ledger.admit(
        &req(POOL_A, "ns/new", "ns/new", due(10)),
        &running_old,
        cap(1),
        t2,
    );
    assert!(
        matches!(v, VerifyVerdict::Queue { live: 1, ahead: 0 }),
        "{v:?}"
    );
}

/// With two slots free, the two oldest waiters are both admissible, and a
/// third, newer cell is not.
#[test]
fn free_slots_go_to_the_oldest_waiters_in_order() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(2, 0, &["ns/r1", "ns/r2"]);
    for (key, minutes) in [("ns/w1", 1), ("ns/w2", 2), ("ns/w3", 3)] {
        let v = ledger.admit(&req(POOL_A, key, key, due(minutes)), &full, cap(2), t0);
        assert!(matches!(v, VerifyVerdict::Queue { .. }), "{key}: {v:?}");
    }
    let freed = observed(0, 0, &["ns/r1", "ns/r2"]);
    let v = ledger.admit(&req(POOL_A, "ns/w3", "ns/w3", due(3)), &freed, cap(2), t0);
    assert!(
        matches!(v, VerifyVerdict::Queue { live: 0, ahead: 2 }),
        "the newest waiter queues behind the two older ones: {v:?}"
    );
    let g2 = ledger.admit(&req(POOL_A, "ns/w2", "ns/w2", due(2)), &freed, cap(2), t0);
    assert!(
        is_admitted(&g2),
        "w2 has one older waiter and two free slots"
    );
    let g1 = ledger.admit(&req(POOL_A, "ns/w1", "ns/w1", due(1)), &freed, cap(2), t0);
    assert!(is_admitted(&g1), "w1 is the oldest");
    let v = ledger.admit(&req(POOL_A, "ns/w3", "ns/w3", due(3)), &freed, cap(2), t0);
    assert!(
        matches!(v, VerifyVerdict::Queue { live: 2, ahead: 0 }),
        "{v:?}"
    );
}

/// A waiter that stops polling (its policy was deleted, its verification
/// disabled, its slot no longer due) must not hold the queue forever: after
/// the TTL it is forgotten and a newer cell takes the slot.
#[test]
fn a_waiter_that_stops_polling_expires() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    let _ = ledger.admit(
        &req(POOL_A, "ns/gone", "ns/gone", due(0)),
        &full,
        cap(1),
        t0,
    );
    let freed = observed(0, 0, &["ns/running"]);

    // Inside the TTL the stale waiter still ranks ahead.
    let inside = t0 + VERIFY_WAITER_TTL - Duration::from_secs(1);
    let v = ledger.admit(
        &req(POOL_A, "ns/live", "ns/live", due(5)),
        &freed,
        cap(1),
        inside,
    );
    assert!(matches!(v, VerifyVerdict::Queue { ahead: 1, .. }), "{v:?}");

    // Past it, the stale waiter is forgotten.
    let past = t0 + VERIFY_WAITER_TTL + Duration::from_secs(1);
    let v = ledger.admit(
        &req(POOL_A, "ns/live", "ns/live", due(5)),
        &freed,
        cap(1),
        past,
    );
    assert!(is_admitted(&v), "{v:?}");
}

/// The TTL comfortably outlasts the jittered queue requeue, so a waiter that
/// IS polling never expires between two of its own polls.
#[test]
fn the_waiter_ttl_outlasts_the_queue_requeue() {
    let worst = (0..200)
        .map(|i| pool_wait_requeue("SnapshotPolicy", Some("ns"), &format!("p{i}")))
        .max()
        .unwrap();
    assert!(worst < VERIFY_WAITER_TTL / 2, "{worst:?}");
}

/// Equal due slots never deadlock: the tie is broken by the Job key, so
/// exactly one of two simultaneous waiters is ranked first.
#[test]
fn equal_due_slots_rank_deterministically() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    let _ = ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &full, cap(1), t0);
    let _ = ledger.admit(&req(POOL_A, "ns/b", "ns/b", due(0)), &full, cap(1), t0);
    let freed = observed(0, 0, &["ns/running"]);
    let b = ledger.admit(&req(POOL_A, "ns/b", "ns/b", due(0)), &freed, cap(1), t0);
    assert!(matches!(b, VerifyVerdict::Queue { ahead: 1, .. }), "{b:?}");
    let a = ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &freed, cap(1), t0);
    assert!(is_admitted(&a), "{a:?}");
}

/// Once the LIST can see a reserved Job, observed truth supersedes the
/// promise (no double count), exactly like the mover pool.
#[test]
fn verify_admission_sweeps_reservations_the_list_can_see() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let VerifyVerdict::Admit(guard) =
        ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &empty(), cap(2), t0)
    else {
        panic!("first admits");
    };
    std::mem::forget(guard); // a guard somehow held past the Job's creation
    let v = ledger.admit(
        &req(POOL_A, "ns/b", "ns/b", due(1)),
        &observed(1, 0, &["ns/a"]),
        cap(2),
        t0,
    );
    assert!(is_admitted(&v), "a counted once, not twice: {v:?}");
}

// --- the verify-pool observation ---------------------------------------

fn verify_job(name: &str, namespace: &str, pool: Option<&str>) -> Job {
    let mut j = job(name, None);
    j.metadata.namespace = Some(namespace.to_string());
    if let Some(value) = pool {
        j.metadata
            .labels
            .get_or_insert_with(Default::default)
            .insert(VERIFY_POOL_LABEL.to_string(), value.to_string());
    }
    j
}

fn finished(mut j: Job) -> Job {
    j.status = Some(
        serde_json::from_value(serde_json::json!({
            "conditions": [{ "type": "Complete", "status": "True" }],
            "succeeded": 1,
        }))
        .unwrap(),
    );
    j
}

/// Verify Jobs of one repository are counted across namespaces and the
/// operator namespace (Central) alike, deep ones included; another
/// repository's count only globally; a terminal Job occupies no slot but is
/// `seen`; an unlabelled (pre-upgrade) Job is invisible.
#[test]
fn the_verify_pool_counts_live_labelled_jobs_of_one_repository() {
    let jobs = vec![
        verify_job("p1-vfy-q-1", "apps", Some(POOL_A)),
        verify_job("p2-vfy-d-1", "media", Some(POOL_A)),
        verify_job("p3-abc-vfy-q-1", "kopiur-system", Some(POOL_A)),
        finished(verify_job("p4-vfy-q-1", "apps", Some(POOL_A))),
        verify_job("p5-vfy-q-1", "apps", Some(POOL_B)),
        verify_job("legacy-vfy-q-1", "apps", None),
    ];
    let observed = observe_labelled(&jobs, VERIFY_POOL_LABEL, POOL_A);
    assert_eq!(observed.repo_live, 3, "{observed:?}");
    assert_eq!(observed.global_live, 4, "{observed:?}");
    assert!(
        observed.seen.contains("apps/p4-vfy-q-1"),
        "terminal is seen"
    );
    assert!(!observed.seen.contains("apps/legacy-vfy-q-1"), "unlabelled");
    // The mover-pool label is a different pool: these Jobs are not in it.
    assert_eq!(observe_pool(&jobs, POOL_A), ObservedPool::default());
}

// --- the composed verify gate (one quorum LIST, then the ledger) ---------

/// Answers every request with `jobs` as a `JobList`, recording each request's
/// path and query.
fn job_list_client(
    jobs: Vec<Job>,
    log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> kube::Client {
    use http::Response;
    use kube::client::Body;
    let svc = tower::service_fn(move |req: http::Request<Body>| {
        let log = log.clone();
        let jobs = jobs.clone();
        async move {
            log.lock().expect("log").push(format!(
                "{} {}?{}",
                req.method(),
                req.uri().path(),
                req.uri().query().unwrap_or_default()
            ));
            let body = serde_json::json!({
                "apiVersion": "batch/v1",
                "kind": "JobList",
                "metadata": {},
                "items": jobs,
            })
            .to_string();
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(http::StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(Body::from(body.into_bytes()))
                    .expect("response"),
            )
        }
    });
    kube::Client::new(svc, "default")
}

/// `maxConcurrentVerifyJobs: 0` is unlimited: no LIST, no lock, no entry.
#[tokio::test]
async fn the_uncapped_verify_gate_makes_no_api_call() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = Context::test_context(job_list_client(Vec::new(), log.clone()));
    let v = admit_verify(&ctx, &req(POOL_A, "ns/a", "ns/a", due(0)), None)
        .await
        .expect("uncapped admits");
    assert!(matches!(v, VerifyAdmission::Uncapped), "{v:?}");
    assert!(log.lock().expect("log").is_empty(), "{:?}", log.lock());
}

/// The capped gate LISTs Jobs by the verify-pool label VALUE (one selector
/// for every namespace and the operator namespace), as a quorum read, and
/// queues when the live count fills the cap.
#[tokio::test]
async fn the_capped_verify_gate_lists_by_pool_value_and_queues_when_full() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let live = vec![
        verify_job("p1-vfy-q-1", "apps", Some(POOL_A)),
        verify_job("p2-abc-vfy-d-1", "kopiur-system", Some(POOL_A)),
    ];
    let ctx = Context::test_context(job_list_client(live, log.clone()));
    let v = admit_verify(
        &ctx,
        &req(POOL_A, "media/p3-vfy-q-1", "media/p3-vfy-q-1", due(0)),
        Some(cap(2)),
    )
    .await
    .expect("gate runs");
    assert!(
        matches!(
            v,
            VerifyAdmission::Queued {
                live: 2,
                ahead: 0,
                ..
            }
        ),
        "{v:?}"
    );
    let calls = log.lock().expect("log").clone();
    assert_eq!(calls.len(), 1, "exactly one LIST: {calls:?}");
    let call = &calls[0];
    assert!(call.starts_with("GET /apis/batch/v1/jobs?"), "{call}");
    let decoded = call
        .replace("%2F", "/")
        .replace("%3D", "=")
        .replace("%2C", ",");
    assert!(
        decoded.contains(&format!("{VERIFY_POOL_LABEL}={POOL_A}")),
        "{decoded}"
    );
    assert!(
        !decoded.contains("resourceVersion"),
        "quorum read: {decoded}"
    );

    // A third slot admits, and the reservation is held until the guard drops.
    let v = admit_verify(
        &ctx,
        &req(POOL_A, "media/p3-vfy-q-1", "media/p3-vfy-q-1", due(0)),
        Some(cap(3)),
    )
    .await
    .expect("gate runs");
    assert!(matches!(v, VerifyAdmission::Admitted(_)), "{v:?}");
}
