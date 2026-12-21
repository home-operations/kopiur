//! #892 final review: what an admitted verify cell's queue place does when
//! its create fails, and the ledger under real thread concurrency.

use super::verify_admission::{cap, due, is_admitted, req};
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Instant;

/// An admitted cell whose create fails FOR GOOD forfeits its place. Without
/// that, the guard put the cell back at the head of the queue on every poll:
/// it was admitted first, failed, was restored, and no other cell of the
/// repository was ever admitted.
#[test]
fn a_cell_whose_create_fails_for_good_does_not_hold_the_queue() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    for _ in 0..3 {
        let VerifyVerdict::Admit(broken) = ledger.admit(
            &req(POOL_A, "ns/broken", "ns/broken", due(0)),
            &empty(),
            cap(1),
            now,
        ) else {
            panic!("the only cell takes the free slot");
        };
        broken.forfeit();
        assert!(
            ledger.waiting_cells_for_test(POOL_A).is_empty(),
            "a forfeited place is gone"
        );
    }
    // The healthy cell is due LATER than the broken one, and is admitted.
    assert!(is_admitted(&ledger.admit(
        &req(POOL_A, "ns/healthy", "ns/healthy", due(10)),
        &empty(),
        cap(1),
        now,
    )));
}

/// An admitted cell whose create fails TRANSIENTLY (the guard just drops)
/// keeps its original place, so a later-due cell does not overtake it.
#[test]
fn a_cell_whose_create_fails_transiently_keeps_its_place() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let VerifyVerdict::Admit(first) = ledger.admit(
        &req(POOL_A, "ns/first", "ns/first", due(0)),
        &empty(),
        cap(1),
        now,
    ) else {
        panic!("the only cell takes the free slot");
    };
    drop(first);
    assert_eq!(ledger.waiting_cells_for_test(POOL_A), ["ns/first"]);
    let later = ledger.admit(
        &req(POOL_A, "ns/later", "ns/later", due(10)),
        &empty(),
        cap(1),
        now,
    );
    assert!(
        matches!(later, VerifyVerdict::Queue { live: 0, ahead: 1 }),
        "{later:?}"
    );
}

/// N OS threads released together by a barrier, each admitting a different
/// cell against one repository with a cap of 2: never more than 2 hold an
/// `Admit` guard at once, and exactly 2 are admitted while all guards are
/// held.
#[test]
fn threads_admitting_together_never_hold_more_than_the_cap() {
    const THREADS: usize = 16;
    let ledger = VerifyAdmissionLedger::default();
    let start = Arc::new(Barrier::new(THREADS));
    // Every thread holds its verdict until all have decided, so the count of
    // guards alive is the count ever admitted.
    let decided = Arc::new(Barrier::new(THREADS));
    let held = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let now = Instant::now();
    let handles: Vec<_> = (0..THREADS)
        .map(|i| {
            let (ledger, start, decided) = (ledger.clone(), start.clone(), decided.clone());
            let (held, peak) = (held.clone(), peak.clone());
            std::thread::spawn(move || {
                let key = format!("ns/cell-{i:02}");
                start.wait();
                let verdict = ledger.admit(&req(POOL_A, &key, &key, due(0)), &empty(), cap(2), now);
                let admitted = is_admitted(&verdict);
                if admitted {
                    let now_held = held.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now_held, Ordering::SeqCst);
                }
                decided.wait();
                if admitted {
                    held.fetch_sub(1, Ordering::SeqCst);
                }
                drop(verdict);
                admitted
            })
        })
        .collect();
    let admitted = handles
        .into_iter()
        .map(|h| h.join().expect("thread"))
        .filter(|a| *a)
        .count();
    assert_eq!(admitted, 2, "exactly the cap is admitted");
    assert_eq!(peak.load(Ordering::SeqCst), 2, "never more than the cap");
}
