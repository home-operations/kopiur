//! #892 fix round: a queued verify cell keeps ONE place in the queue while its
//! due slot (and so its per-slot Job key) moves on, or its tier changes.
//!
//! A never-verified cell's due slot advances every cron period, so a waiter
//! keyed by the per-slot Job key left a stale, OLDER entry behind on every
//! advance. Each stale entry ranked ahead of every live cell, its own new key
//! included, and with a cadence shorter than the waiter TTL one was always
//! alive: no verify on the repository was ever admitted again.

use super::verify_admission::{cap, due, is_admitted, req};
use super::*;

use std::time::{Duration, Instant};

/// One cell re-registers under a NEW slot's Job key while queued. Its old
/// entry must not rank ahead of it, it keeps its ORIGINAL (older) due slot,
/// and so it is admitted ahead of a cell that queued after it.
#[test]
fn a_cell_that_moves_to_a_new_slot_keeps_its_place() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    // Cell A queues for slot 0; cell B for slot 1.
    let v = ledger.admit(
        &req(POOL_A, "cell-a", "ns/a-vfy-q-0", due(0)),
        &full,
        cap(1),
        t0,
    );
    assert!(matches!(v, VerifyVerdict::Queue { ahead: 0, .. }), "{v:?}");
    let v = ledger.admit(
        &req(POOL_A, "cell-b", "ns/b-vfy-q-1", due(1)),
        &full,
        cap(1),
        t0,
    );
    assert!(matches!(v, VerifyVerdict::Queue { ahead: 1, .. }), "{v:?}");

    // A minute later A's due slot has moved on (slot 2, a new Job key), the
    // running verify finished, and A polls: it is still first, not behind
    // its own stale slot-0 entry nor behind B (whose slot 1 is newer than
    // A's ORIGINAL slot 0).
    let freed = observed(0, 0, &["ns/running"]);
    let t1 = t0 + Duration::from_secs(60);
    let v = ledger.admit(
        &req(POOL_A, "cell-b", "ns/b-vfy-q-1", due(1)),
        &freed,
        cap(1),
        t1,
    );
    assert!(
        matches!(v, VerifyVerdict::Queue { ahead: 1, .. }),
        "B is behind A's original slot: {v:?}"
    );
    let v = ledger.admit(
        &req(POOL_A, "cell-a", "ns/a-vfy-q-2", due(2)),
        &freed,
        cap(1),
        t1,
    );
    assert!(
        is_admitted(&v),
        "A keeps its place across the slot change: {v:?}"
    );
}

/// The same holds for a tier change while queued, in either direction: the
/// two tiers' Job keys are different strings, but the cell is the same.
/// (Both directions, so the test cannot pass by the lexical order of `q`/`d`.)
#[test]
fn a_cell_that_changes_tier_while_queued_keeps_its_place() {
    for (before, after) in [
        ("ns/a-vfy-q-0", "ns/a-vfy-d-0"),
        ("ns/a-vfy-d-0", "ns/a-vfy-q-0"),
    ] {
        let ledger = VerifyAdmissionLedger::default();
        let t0 = Instant::now();
        let full = observed(1, 0, &["ns/running"]);
        let _ = ledger.admit(&req(POOL_A, "cell-a", before, due(0)), &full, cap(1), t0);
        let freed = observed(0, 0, &["ns/running"]);
        let v = ledger.admit(&req(POOL_A, "cell-a", after, due(0)), &freed, cap(1), t0);
        assert!(is_admitted(&v), "{before} -> {after}: {v:?}");
    }
}

/// The reviewer's deadlock, simulated end to end on the ledger: two
/// never-verified cells, an every-minute cron (well under the 150s waiter
/// TTL), cap 1, each verify running 45s, each cell polling every 30s. Every
/// minute each cell's due slot (and Job key) moves on. Both cells must keep
/// getting admitted, and never two at once.
#[test]
fn two_never_verified_cells_on_a_one_minute_cron_both_keep_running() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let mut running: Option<(&str, String, u64)> = None; // (cell, job, finish_at_s)
    let mut seen: Vec<String> = Vec::new();
    let mut admitted: BTreeMap<&str, usize> = BTreeMap::new();
    for step in 0..40u64 {
        let now_s = step * 30;
        let slot_min = (now_s / 60) as i64;
        for cell in ["cell-a", "cell-b"] {
            if running.as_ref().is_some_and(|(c, _, _)| *c == cell) {
                continue; // its Job exists: the cell is Running, it does not poll
            }
            let live = running
                .as_ref()
                .filter(|(_, _, end)| *end > now_s)
                .map_or(0, |_| 1);
            let seen_refs: Vec<&str> = seen.iter().map(String::as_str).collect();
            let obs = observed(live, 0, &seen_refs);
            let job = format!("ns/{cell}-vfy-q-{slot_min}");
            let now = t0 + Duration::from_secs(now_s);
            if let VerifyVerdict::Admit(guard) =
                ledger.admit(&req(POOL_A, cell, &job, due(slot_min)), &obs, cap(1), now)
            {
                assert_eq!(live, 0, "admitted {cell} beside a live verify at {now_s}s");
                guard.created(); // the Job was created
                seen.push(job.clone());
                running = Some((cell, job, now_s + 45));
                *admitted.entry(cell).or_default() += 1;
            }
        }
        // A finished verify's cell becomes a polling cell again.
        if running.as_ref().is_some_and(|(_, _, end)| *end <= now_s) {
            running = None;
        }
    }
    for cell in ["cell-a", "cell-b"] {
        assert!(
            admitted.get(cell).copied().unwrap_or(0) >= 3,
            "{cell} starved: {admitted:?}"
        );
    }
}

// --- re-review Minors: idle slots behind a silent cell, failed creates ----

/// A queued cell that stops waiting (it became `Held` or `NotDue`) withdraws
/// its entry, so a free slot goes to the next cell at once instead of idling
/// for up to the waiter TTL behind the silent cell's old place.
#[test]
fn a_withdrawn_cell_no_longer_holds_its_place() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    let _ = ledger.admit(&req(POOL_A, "cell-a", "ns/a-0", due(0)), &full, cap(1), t0);
    let _ = ledger.admit(&req(POOL_A, "cell-b", "ns/b-1", due(1)), &full, cap(1), t0);
    assert_eq!(ledger.waiting_cells_for_test(POOL_A), ["cell-a", "cell-b"]);

    ledger.withdraw(POOL_A, "cell-a");
    assert_eq!(ledger.waiting_cells_for_test(POOL_A), ["cell-b"]);
    let freed = observed(0, 0, &["ns/running"]);
    let v = ledger.admit(&req(POOL_A, "cell-b", "ns/b-1", due(1)), &freed, cap(1), t0);
    assert!(
        is_admitted(&v),
        "B must not idle behind the withdrawn A: {v:?}"
    );
    // Withdrawing an unknown cell, or from an unknown pool, is a no-op.
    ledger.withdraw(POOL_A, "nobody");
    ledger.withdraw(POOL_B, "cell-a");
}

/// An admitted cell whose Job create FAILS (the guard drops without
/// `created()`) gets its ORIGINAL queue place back, so a later-due cell does
/// not overtake it on the retry. A successful create removes the entry.
#[test]
fn a_failed_create_restores_the_cells_original_place() {
    let ledger = VerifyAdmissionLedger::default();
    let t0 = Instant::now();
    let full = observed(1, 0, &["ns/running"]);
    // A queues first (slot 0) while the pool is full.
    let _ = ledger.admit(&req(POOL_A, "cell-a", "ns/a-0", due(0)), &full, cap(1), t0);
    let freed = observed(0, 0, &["ns/running"]);
    // A is admitted (now due at slot 2), and its create fails.
    let VerifyVerdict::Admit(guard) =
        ledger.admit(&req(POOL_A, "cell-a", "ns/a-2", due(2)), &freed, cap(1), t0)
    else {
        panic!("A is admitted");
    };
    assert!(ledger.waiting_cells_for_test(POOL_A).is_empty());
    drop(guard); // the apply failed: no Job
    assert_eq!(ledger.waiting_cells_for_test(POOL_A), ["cell-a"]);

    // B, due at slot 1, polls before A retries: A's restored slot 0 is ahead.
    let v = ledger.admit(&req(POOL_A, "cell-b", "ns/b-1", due(1)), &freed, cap(1), t0);
    assert!(
        matches!(v, VerifyVerdict::Queue { ahead: 1, .. }),
        "A keeps slot 0 after its failed create: {v:?}"
    );
    // A retries, is admitted, and this time the create succeeds.
    let VerifyVerdict::Admit(guard) =
        ledger.admit(&req(POOL_A, "cell-a", "ns/a-2", due(2)), &freed, cap(1), t0)
    else {
        panic!("A is admitted on the retry");
    };
    guard.created();
    assert_eq!(ledger.waiting_cells_for_test(POOL_A), ["cell-b"]);
}
