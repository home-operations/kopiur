//! The gates serialize LIST → admission per pool (#892), so a newer LIST
//! cannot retire a created Job's reservation while an older LIST that
//! predates the Job is still on its way.
//!
//! Every race test drives the same three-party interleaving against a real
//! gate, with a cap of 1:
//!
//! 1. B's gate issues its Job LIST, and the response is held back;
//! 2. A is admitted and creates its Job;
//! 3. C's fresh LIST shows A's Job, which retires A's reservation;
//! 4. B's LIST answers, with the Jobs that existed at step 1: none.
//!
//! Unserialized, B then finds neither A's Job nor A's reservation and is
//! admitted beside A. Serialized, A and C cannot enter until B has decided,
//! so the same script admits exactly one run.

use super::verify_admission::{cap, due, req};
use super::*;

use std::sync::Arc;
use std::time::Duration;

use kopiur_testkit::{StalledJobList, stalled_job_list_client};

/// How long A and C are given to run while B's LIST is held back. Without
/// the serialization they finish in a few milliseconds (which is the bug);
/// with it they are waiting on B and this simply elapses.
const HEAD_START: Duration = Duration::from_millis(300);

fn pooled_job(label: &str, pool: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": name, "namespace": "ns", "labels": { label: pool } },
        "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
    })
}

fn stalled_ctx() -> (Arc<Context>, StalledJobList) {
    let (client, lists) = stalled_job_list_client("ns");
    (Arc::new(Context::test_context(client)), lists)
}

async fn until_stalled(lists: &StalledJobList) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !lists.is_stalled() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("B's LIST reaches the apiserver");
}

/// Run B (first, its LIST held back) against A-then-C, release B's LIST once
/// A and C had their head start, and return how many of the three were
/// admitted. `run(who)` drives one gate call and says whether it was
/// admitted; the admitted guard must stay alive inside it until the count is
/// taken, which the `Held` it returns does.
async fn admitted_in_the_three_party_race<F, Fut, Held>(lists: StalledJobList, run: F) -> usize
where
    F: Fn(&'static str) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Option<Held>> + Send + 'static,
    Held: Send + 'static,
{
    let run = Arc::new(run);
    let b = tokio::spawn({
        let run = Arc::clone(&run);
        async move { run("b").await }
    });
    until_stalled(&lists).await;
    let mut a_then_c = tokio::spawn({
        let run = Arc::clone(&run);
        async move {
            let a = run("a").await;
            let c = run("c").await;
            (a, c)
        }
    });
    let early = tokio::time::timeout(HEAD_START, &mut a_then_c).await;
    lists.release();
    let b = b.await.expect("B's gate returns");
    let (a, c) = match early {
        Ok(done) => done.expect("A and C return"),
        Err(_) => a_then_c.await.expect("A and C return"),
    };
    [a, b, c].iter().filter(|held| held.is_some()).count()
}

// --- the verify gate ---------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_verify_list_cannot_blind_an_older_one_in_flight() {
    let (ctx, lists) = stalled_ctx();
    let jobs = lists.clone();
    let gate_ctx = Arc::clone(&ctx);
    let admitted = admitted_in_the_three_party_race(lists, move |who| {
        let (ctx, jobs) = (Arc::clone(&gate_ctx), jobs.clone());
        async move {
            // A is due first, then B, then C: none is held back by the queue
            // for a reason other than the slot.
            let (key, slot) = match who {
                "a" => ("ns/a", due(0)),
                "b" => ("ns/b", due(1)),
                _ => ("ns/c", due(2)),
            };
            let verdict = admit_verify(&ctx, &req(POOL_A, key, key, slot), Some(cap(1)))
                .await
                .expect("the gate runs");
            match (verdict, who) {
                (VerifyAdmission::Admitted(guard), "a") => {
                    jobs.add_job(pooled_job(VERIFY_POOL_LABEL, POOL_A, "a"));
                    guard.created();
                    Some(None)
                }
                (VerifyAdmission::Admitted(guard), _) => Some(Some(guard)),
                (VerifyAdmission::Queued { .. } | VerifyAdmission::Uncapped, _) => None,
            }
        }
    })
    .await;
    assert_eq!(admitted, 1, "a cap of 1 admits one verify, not {admitted}");
    assert_eq!(
        ctx.verify_admissions.locks_for_test().entries_for_test(),
        0,
        "an idle pool keeps no lock entry"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verifies_of_two_repositories_do_not_wait_on_each_other() {
    let (ctx, lists) = stalled_ctx();
    let b = tokio::spawn({
        let ctx = Arc::clone(&ctx);
        async move { admit_verify(&ctx, &req(POOL_A, "ns/b", "ns/b", due(0)), Some(cap(1))).await }
    });
    until_stalled(&lists).await;
    // POOL_A's gate is mid-LIST. POOL_B's runs to completion regardless.
    let other = tokio::time::timeout(
        Duration::from_secs(10),
        admit_verify(&ctx, &req(POOL_B, "ns/d", "ns/d", due(0)), Some(cap(1))),
    )
    .await
    .expect("another repository's verify is not held behind POOL_A's LIST")
    .expect("the gate runs");
    assert!(matches!(other, VerifyAdmission::Admitted(_)), "{other:?}");
    assert!(!b.is_finished(), "POOL_A's LIST is still held back");
    lists.release();
    let b = b.await.expect("joins").expect("the gate runs");
    assert!(matches!(b, VerifyAdmission::Admitted(_)), "{b:?}");
}

// --- the mover-pool gate -----------------------------------------------------

async fn backup_gate(
    ctx: &Context,
    jobs: &StalledJobList,
    pool: &str,
    who: &'static str,
    caps: PoolCaps,
) -> Option<Option<AdmissionGuard>> {
    let key = format!("ns/{who}");
    let verdict = admit_or_park(ctx, pool, &key, PoolClass::Backup, caps)
        .await
        .expect("the gate runs");
    match (verdict, who) {
        (LedgerVerdict::Admit { reservation }, "a") => {
            jobs.add_job(pooled_job(REPO_POOL_LABEL, pool, "a"));
            if let Some(reservation) = &reservation {
                reservation.created();
            }
            Some(None)
        }
        (LedgerVerdict::Admit { reservation }, _) => Some(reservation),
        (LedgerVerdict::Park { .. }, _) => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_pool_list_cannot_blind_an_older_one_in_flight() {
    let (ctx, lists) = stalled_ctx();
    let jobs = lists.clone();
    let gate_ctx = Arc::clone(&ctx);
    let admitted = admitted_in_the_three_party_race(lists, move |who| {
        let (ctx, jobs) = (Arc::clone(&gate_ctx), jobs.clone());
        async move { backup_gate(&ctx, &jobs, POOL_A, who, repo_cap(1)).await }
    })
    .await;
    assert_eq!(admitted, 1, "a cap of 1 admits one backup, not {admitted}");
    assert_eq!(
        ctx.pool_admissions.locks_for_test().entries_for_test(),
        0,
        "an idle pool keeps no lock entry"
    );
}

/// The cluster-wide cap reads every repository's reservations, so there the
/// race crosses repositories: A and C are in another pool than B.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn under_a_cluster_wide_cap_the_race_is_closed_across_repositories() {
    let (ctx, lists) = stalled_ctx();
    let jobs = lists.clone();
    let gate_ctx = Arc::clone(&ctx);
    let admitted = admitted_in_the_three_party_race(lists, move |who| {
        let (ctx, jobs) = (Arc::clone(&gate_ctx), jobs.clone());
        let pool = if who == "b" { POOL_B } else { POOL_A };
        async move { backup_gate(&ctx, &jobs, pool, who, global_cap(1)).await }
    })
    .await;
    assert_eq!(
        admitted, 1,
        "a cluster cap of 1 admits one run, not {admitted}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backups_of_two_repositories_do_not_wait_on_each_other() {
    let (ctx, lists) = stalled_ctx();
    let b = tokio::spawn({
        let ctx = Arc::clone(&ctx);
        async move { admit_or_park(&ctx, POOL_A, "ns/b", PoolClass::Backup, repo_cap(1)).await }
    });
    until_stalled(&lists).await;
    let other = tokio::time::timeout(
        Duration::from_secs(10),
        admit_or_park(&ctx, POOL_B, "ns/d", PoolClass::Backup, repo_cap(1)),
    )
    .await
    .expect("another repository's backup is not held behind POOL_A's LIST")
    .expect("the gate runs");
    assert!(is_admit(&other), "{other:?}");
    assert!(!b.is_finished(), "POOL_A's LIST is still held back");
    lists.release();
    assert!(is_admit(&b.await.expect("joins").expect("the gate runs")));
}

/// The uncapped default takes no lock and sends no LIST, even while another
/// repository's gate is mid-LIST.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_uncapped_path_takes_no_lock() {
    let (ctx, lists) = stalled_ctx();
    let b = tokio::spawn({
        let ctx = Arc::clone(&ctx);
        async move { admit_or_park(&ctx, POOL_A, "ns/b", PoolClass::Backup, repo_cap(1)).await }
    });
    until_stalled(&lists).await;
    let uncapped = PoolCaps {
        repo: None,
        global: None,
    };
    let v = admit_or_park(&ctx, POOL_A, "ns/u", PoolClass::Backup, uncapped)
        .await
        .expect("the gate runs");
    assert!(
        matches!(v, LedgerVerdict::Admit { reservation: None }),
        "{v:?}"
    );
    assert!(matches!(
        admit_verify(&ctx, &req(POOL_A, "ns/u", "ns/u", due(0)), None).await,
        Ok(VerifyAdmission::Uncapped)
    ));
    lists.release();
    b.await.expect("joins").expect("the gate runs");
}

// --- the ledger: a sweep stays inside its lock's scope -------------------------

/// Without a cluster-wide cap an admission holds only its own pool's lock, so
/// it must not retire another pool's reservation: that pool's older LIST may
/// still be in flight.
#[test]
fn a_repo_capped_admission_retires_only_its_own_pools_reservations() {
    let ledger = AdmissionLedger::default();
    let LedgerVerdict::Admit {
        reservation: Some(a),
    } = admit_backup(&ledger, POOL_A, "ns/a", &empty(), repo_cap(1))
    else {
        panic!("A is admitted");
    };
    a.created();
    drop(a);
    // POOL_B's cluster-wide LIST shows A's Job; POOL_A's reservation stays.
    let seen_a = observed(0, 1, &["ns/a"]);
    drop(admit_backup(&ledger, POOL_B, "ns/x", &seen_a, repo_cap(1)));
    assert_eq!(ledger.outstanding()[POOL_A].len(), 1);
    // POOL_A's own admission retires it.
    let b = admit_backup(
        &ledger,
        POOL_A,
        "ns/b",
        &observed(1, 1, &["ns/a"]),
        repo_cap(2),
    );
    assert!(is_admit(&b), "counted once: {b:?}");
    drop(b);
    assert!(ledger.outstanding().is_empty());
}
