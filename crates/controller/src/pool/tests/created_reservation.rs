use super::verify_admission::{cap, due, is_admitted, req};
use super::*;

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

// --- a created Job's reservation outlives the create ------------------------
//
// The interleaving every test here drives: B's LIST is ISSUED before A creates
// its Job and ARRIVES after A's create returned. B's observation is therefore
// empty, and — before this fix — so was the ledger, because A's guard released
// on the create. B then started a second Job on a cap of 1.

fn delete_cap_1() -> DeleteCaps {
    DeleteCaps {
        repo: NonZeroUsize::new(1).unwrap(),
        global: None,
    }
}

/// A's admission, taken through to a created Job, with its guard dropped the
/// way the launch path drops it once the apply returned.
fn backup_a_created(ledger: &AdmissionLedger) {
    let LedgerVerdict::Admit {
        reservation: Some(a),
    } = admit_backup(ledger, POOL_A, "ns/a", &empty(), repo_cap(1))
    else {
        panic!("A must be admitted into an empty pool");
    };
    a.created();
    drop(a);
}

#[test]
fn a_backup_deciding_on_a_list_older_than_the_create_still_parks() {
    let ledger = AdmissionLedger::default();
    let stale = empty(); // B's LIST, issued before A's Job existed
    backup_a_created(&ledger);
    let b = admit_backup(&ledger, POOL_A, "ns/b", &stale, repo_cap(1));
    assert_eq!(
        park_counts(&b),
        Some((1, 1)),
        "A's created Job must still hold its slot against a LIST that predates it"
    );
}

#[test]
fn a_list_that_sees_the_created_job_counts_it_once() {
    let ledger = AdmissionLedger::default();
    backup_a_created(&ledger);
    // The LIST now shows A's Job live: the reservation is swept, so the Job is
    // counted once (by the LIST), not twice.
    let b = admit_backup(
        &ledger,
        POOL_A,
        "ns/b",
        &observed(1, 1, &["ns/a"]),
        repo_cap(2),
    );
    assert!(is_admit(&b), "1 live + 0 reserved < 2: {b:?}");
    drop(b);
    assert!(ledger.outstanding().is_empty());
    // And once A's Job is terminal the slot is free.
    let ledger = AdmissionLedger::default();
    backup_a_created(&ledger);
    let b = admit_backup(
        &ledger,
        POOL_A,
        "ns/b",
        &observed(0, 0, &["ns/a"]),
        repo_cap(1),
    );
    assert!(is_admit(&b), "{b:?}");
}

#[test]
fn a_created_backup_reservation_no_list_ever_sees_expires() {
    let ledger = AdmissionLedger::default();
    backup_a_created(&ledger);
    let now = Instant::now();
    ledger.expire_for_test(now + CREATED_RESERVATION_TTL - Duration::from_secs(1));
    assert_eq!(ledger.outstanding()[POOL_A].len(), 1, "not expired yet");
    ledger.expire_for_test(now + CREATED_RESERVATION_TTL + Duration::from_secs(1));
    assert!(
        ledger.outstanding().is_empty(),
        "a Job deleted before any LIST saw it must not hold the slot forever"
    );
    assert!(is_admit(&admit_backup(
        &ledger,
        POOL_A,
        "ns/b",
        &empty(),
        repo_cap(1)
    )));
}

#[test]
fn a_backup_guard_dropped_without_a_created_job_releases_at_once() {
    let ledger = AdmissionLedger::default();
    let a = admit_backup(&ledger, POOL_A, "ns/a", &empty(), repo_cap(1));
    assert!(is_admit(&a));
    drop(a); // the launch failed before the Job existed
    assert!(ledger.outstanding().is_empty());
    assert!(is_admit(&admit_backup(
        &ledger,
        POOL_A,
        "ns/b",
        &empty(),
        repo_cap(1)
    )));
}

/// An in-flight reservation (guard still held) is never expired, however long
/// the launch path takes.
#[test]
fn a_reservation_still_being_launched_never_expires() {
    let ledger = AdmissionLedger::default();
    let a = admit_backup(&ledger, POOL_A, "ns/a", &empty(), repo_cap(1));
    ledger.expire_for_test(Instant::now() + CREATED_RESERVATION_TTL * 10);
    assert_eq!(ledger.outstanding()[POOL_A].len(), 1);
    drop(a);
}

/// The restore path's unconditional reservation follows the same lifecycle.
#[test]
fn a_created_restore_reservation_parks_a_backup_on_a_stale_list() {
    let ledger = AdmissionLedger::default();
    let stale = empty();
    let r = ledger.reserve(POOL_A, "ns/restore", &empty(), repo_cap(1));
    r.created();
    drop(r);
    let b = admit_backup(&ledger, POOL_A, "ns/b", &stale, repo_cap(1));
    assert_eq!(park_counts(&b), Some((1, 1)), "{b:?}");
}

// --- the delete ledger -------------------------------------------------------

fn delete_a_created(ledger: &DeleteAdmissionLedger) {
    let DeleteVerdict::Admit(a) = ledger.admit("repo", "ns/wave-a", &empty(), delete_cap_1())
    else {
        panic!("wave A must be admitted");
    };
    a.created();
    drop(a);
}

#[test]
fn a_delete_wave_deciding_on_a_list_older_than_the_create_still_parks() {
    let ledger = DeleteAdmissionLedger::default();
    let stale = empty();
    delete_a_created(&ledger);
    let b = ledger.admit("repo", "ns/wave-b", &stale, delete_cap_1());
    assert!(
        matches!(b, DeleteVerdict::Park { repo_live: 1, .. }),
        "{b:?}"
    );
    // The SAME wave still falls through to the create's 409 dedup: a
    // reservation never counts against its own Job.
    let again = ledger.admit("repo", "ns/wave-a", &stale, delete_cap_1());
    assert!(matches!(again, DeleteVerdict::Admit(_)), "{again:?}");
}

/// A second reconcile of the same wave that loses the create race (409) drops
/// its guard without `created()`; that must not release the reservation the
/// winning reconcile already converted.
#[test]
fn a_sibling_guard_dropping_does_not_release_a_created_reservation() {
    let ledger = DeleteAdmissionLedger::default();
    delete_a_created(&ledger);
    let DeleteVerdict::Admit(sibling) = ledger.admit("repo", "ns/wave-a", &empty(), delete_cap_1())
    else {
        panic!("the same wave is never parked behind itself");
    };
    drop(sibling);
    let b = ledger.admit("repo", "ns/wave-b", &empty(), delete_cap_1());
    assert!(
        matches!(b, DeleteVerdict::Park { repo_live: 1, .. }),
        "{b:?}"
    );
}

#[test]
fn a_delete_list_that_sees_the_created_job_counts_it_once_and_expiry_frees_it() {
    let ledger = DeleteAdmissionLedger::default();
    delete_a_created(&ledger);
    let b = ledger.admit(
        "repo",
        "ns/wave-b",
        &observed(1, 1, &["ns/wave-a"]),
        delete_cap_1(),
    );
    assert!(
        matches!(
            b,
            DeleteVerdict::Park {
                repo_live: 1,
                global_live: 1
            }
        ),
        "counted once, by the LIST: {b:?}"
    );

    let ledger = DeleteAdmissionLedger::default();
    delete_a_created(&ledger);
    ledger.expire_for_test(Instant::now() + CREATED_RESERVATION_TTL + Duration::from_secs(1));
    let b = ledger.admit("repo", "ns/wave-b", &empty(), delete_cap_1());
    assert!(matches!(b, DeleteVerdict::Admit(_)), "{b:?}");
}

/// The dispatcher reports the batch Jobs its LIST shows FINISHED, which
/// releases a created wave's reservation even though no new wave is being
/// admitted, so the Job can be reaped without the next wave waiting out the
/// expiry.
#[test]
fn a_finished_batch_job_releases_its_created_reservation() {
    let ledger = DeleteAdmissionLedger::default();
    delete_a_created(&ledger);
    ledger.finished(&observed(0, 0, &["ns/unrelated"]).seen);
    let b = ledger.admit("repo", "ns/wave-b", &empty(), delete_cap_1());
    assert!(
        matches!(b, DeleteVerdict::Park { .. }),
        "not finished: {b:?}"
    );
    ledger.finished(&observed(0, 0, &["ns/wave-a"]).seen);
    let b = ledger.admit("repo", "ns/wave-b", &empty(), delete_cap_1());
    assert!(matches!(b, DeleteVerdict::Admit(_)), "{b:?}");
}

/// A reservation still being launched is not released by a finished Job of
/// the same name: its wave has not created its Job yet.
#[test]
fn a_finished_job_does_not_release_a_reservation_still_launching() {
    let ledger = DeleteAdmissionLedger::default();
    let a = ledger.admit("repo", "ns/wave-a", &empty(), delete_cap_1());
    ledger.finished(&observed(0, 0, &["ns/wave-a"]).seen);
    let b = ledger.admit("repo", "ns/wave-b", &empty(), delete_cap_1());
    assert!(matches!(b, DeleteVerdict::Park { .. }), "{b:?}");
    drop(a);
}

#[test]
fn a_delete_guard_dropped_without_a_created_job_releases_at_once() {
    let ledger = DeleteAdmissionLedger::default();
    let a = ledger.admit("repo", "ns/wave-a", &empty(), delete_cap_1());
    drop(a);
    let b = ledger.admit("repo", "ns/wave-b", &empty(), delete_cap_1());
    assert!(matches!(b, DeleteVerdict::Admit(_)), "{b:?}");
}

// --- the verify ledger (#892) ------------------------------------------------

fn verify_a_created(ledger: &VerifyAdmissionLedger, now: Instant) {
    let VerifyVerdict::Admit(a) =
        ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &empty(), cap(1), now)
    else {
        panic!("A must be admitted");
    };
    a.created();
}

/// The reported race: with a cap of 1, policies A and B both issue the Job
/// LIST before A creates its Job, and B's response arrives after A's apply
/// succeeded.
#[test]
fn a_verify_deciding_on_a_list_older_than_the_create_still_queues() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let stale = empty();
    verify_a_created(&ledger, now);
    let b = ledger.admit(&req(POOL_A, "ns/b", "ns/b", due(1)), &stale, cap(1), now);
    assert!(
        matches!(b, VerifyVerdict::Queue { live: 1, ahead: 0 }),
        "A's created verify must still hold the slot: {b:?}"
    );
}

#[test]
fn a_verify_list_that_sees_the_created_job_counts_it_once() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    verify_a_created(&ledger, now);
    let b = ledger.admit(
        &req(POOL_A, "ns/b", "ns/b", due(1)),
        &observed(1, 0, &["ns/a"]),
        cap(2),
        now,
    );
    assert!(is_admitted(&b), "1 live + 0 reserved < 2: {b:?}");
}

#[test]
fn a_created_verify_reservation_no_list_ever_sees_expires() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    verify_a_created(&ledger, now);
    let before = now + CREATED_RESERVATION_TTL - Duration::from_secs(1);
    let b = ledger.admit(
        &req(POOL_A, "ns/b", "ns/b", due(1)),
        &empty(),
        cap(1),
        before,
    );
    assert!(matches!(b, VerifyVerdict::Queue { live: 1, .. }), "{b:?}");
    let after = now + CREATED_RESERVATION_TTL + Duration::from_secs(1);
    let b = ledger.admit(
        &req(POOL_A, "ns/b", "ns/b", due(1)),
        &empty(),
        cap(1),
        after,
    );
    assert!(is_admitted(&b), "{b:?}");
}

#[test]
fn a_verify_guard_dropped_without_a_created_job_releases_at_once() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let a = ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &empty(), cap(1), now);
    drop(a); // a transient create failure: the cell keeps its queue place
    let b = ledger.admit(&req(POOL_A, "ns/b", "ns/b", due(1)), &empty(), cap(1), now);
    assert!(
        matches!(b, VerifyVerdict::Queue { live: 0, ahead: 1 }),
        "no reservation is left; B waits only behind A's restored queue place: {b:?}"
    );
    let a = ledger.admit(&req(POOL_A, "ns/a", "ns/a", due(0)), &empty(), cap(1), now);
    assert!(is_admitted(&a), "{a:?}");
}
