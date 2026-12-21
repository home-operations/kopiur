//! #892 re-review: `verify_step` against ONE ledger across several polls of
//! one cell — the wiring between the step and the verify queue.

use super::verify_cap::{Seen, live_verify_job, named_repo, target, verify_apiserver};
use super::*;

use kopiur_api::common::ConcurrencySpec;
use kube::ResourceExt;

/// A context whose repository has a verify cap of 1, already taken by another
/// policy's live verify Job, so every due cell of ours queues.
fn full_repo_ctx() -> (crate::context::Context, ResolvedRepository) {
    let mut repo = named_repo("nas");
    repo.concurrency = Some(ConcurrencySpec {
        max_concurrent_verify_jobs: Some(1),
        ..Default::default()
    });
    let pool = verify_pool_key(&repo);
    let seen: Seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctx = crate::context::Context::test_context(verify_apiserver(
        seen,
        vec![live_verify_job("other-vfy-q-1", "media", &pool)],
    ));
    (ctx, repo)
}

fn every_minute_policy(tier: &str) -> SnapshotPolicy {
    let mut policy = policy_json(serde_json::json!({
        "repository": { "name": "nas" },
        "sources": [{ "pvc": { "name": "data" } }],
        "verification": { tier: { "schedule": { "cron": "* * * * *" } } },
    }));
    // The pre-flight builds the Job, whose owner reference needs a UID. The
    // name, so the cron seed is what it was without one.
    policy.metadata.uid = Some("pg".into());
    policy
}

fn at(unix: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(unix, 0).unwrap()
}

/// `policy`'s cell key, as `verify_step` computes it for an in-namespace,
/// single-repository, non-selector cell.
fn our_cell(policy: &SnapshotPolicy) -> String {
    let namespace = policy
        .namespace()
        .expect("the fixture policy is namespaced");
    verify_cell_key(&namespace, &policy.name_any(), None, None)
}

/// A never-verified cell on an every-minute cron is due for a NEW slot (a new
/// Job name) on every poll a minute apart. Both polls queue, and the ledger
/// holds exactly ONE waiter for the cell — not one per slot.
#[tokio::test]
async fn one_cell_polled_across_two_slots_holds_one_queue_place() {
    let (ctx, repo) = full_repo_ctx();
    let policy = every_minute_policy("quick");
    let spec_ref = rref("Repository", None, "nas");
    let t = target(&spec_ref, &repo, None, None);
    let mut slots = Vec::new();
    for now in [at(1_800_000_000), at(1_800_000_060)] {
        let out = verify_step_at(&policy, &ctx, &t, "ns", false, false, now)
            .await
            .expect("step");
        let VerifyCellOutcome::Queued { live: 1, .. } = out.outcome else {
            panic!("the cap is full, so the cell queues: {out:?}");
        };
        slots.push(due_tier(
            policy.spec.verification.as_ref().unwrap(),
            "pg",
            None,
            now,
            None,
            true,
        ));
    }
    assert_ne!(slots[0], slots[1], "the two polls were for different slots");
    assert_eq!(
        ctx.verify_admissions
            .waiting_cells_for_test(&verify_pool_key(&repo)),
        [our_cell(&policy)],
        "one cell, one queue place"
    );
}

/// A queued cell that becomes NOT DUE (here: the #168 gate locks it, as a
/// stand-in for any not-due pass) withdraws its place.
#[tokio::test]
async fn a_queued_cell_that_is_no_longer_due_withdraws() {
    let (ctx, repo) = full_repo_ctx();
    let policy = every_minute_policy("quick");
    let spec_ref = rref("Repository", None, "nas");
    let now = at(1_800_000_000);
    let queued = verify_step_at(
        &policy,
        &ctx,
        &target(&spec_ref, &repo, None, None),
        "ns",
        false,
        false,
        now,
    )
    .await
    .expect("step");
    assert!(
        matches!(queued.outcome, VerifyCellOutcome::Queued { .. }),
        "{queued:?}"
    );

    let mut locked = target(&spec_ref, &repo, None, None);
    locked.has_successful = false;
    let out = verify_step_at(&policy, &ctx, &locked, "ns", false, false, now)
        .await
        .expect("step");
    assert_eq!(out.outcome, VerifyCellOutcome::NotDue);
    assert!(
        ctx.verify_admissions
            .waiting_cells_for_test(&verify_pool_key(&repo))
            .is_empty()
    );
}

/// A queued deep cell that becomes HELD (another member's deep Job started
/// this pass) withdraws its place too.
#[tokio::test]
async fn a_queued_cell_that_becomes_held_withdraws() {
    let (ctx, repo) = full_repo_ctx();
    let policy = every_minute_policy("deep");
    let spec_ref = rref("Repository", None, "nas");
    let t = target(&spec_ref, &repo, None, None);
    let now = at(1_800_000_000);
    let queued = verify_step_at(&policy, &ctx, &t, "ns", false, false, now)
        .await
        .expect("step");
    assert!(
        matches!(queued.outcome, VerifyCellOutcome::Queued { .. }),
        "{queued:?}"
    );

    let out = verify_step_at(&policy, &ctx, &t, "ns", false, true, now)
        .await
        .expect("step");
    assert_eq!(out.outcome, VerifyCellOutcome::Held);
    assert!(
        ctx.verify_admissions
            .waiting_cells_for_test(&verify_pool_key(&repo))
            .is_empty()
    );
}
