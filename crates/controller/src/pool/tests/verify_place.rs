//! #892 final review: what an admitted verify cell's queue place does when
//! its create fails, and the ledger under real thread concurrency.

use super::verify_admission::{cap, due, is_admitted, req};
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Instant;

/// An admitted cell whose create fails FOR GOOD goes to the BACK of the
/// queue. Before, the guard put it back at the head on every poll: it was
/// admitted first, failed, was restored, and no other cell of the repository
/// was ever admitted.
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
    }
    // The healthy cell is due LATER than the broken one, and is admitted.
    assert!(is_admitted(&ledger.admit(
        &req(POOL_A, "ns/healthy", "ns/healthy", due(10)),
        &empty(),
        cap(1),
        now,
    )));
}

/// Re-review: forfeiting must put the cell BEHIND the others, not merely drop
/// its place. With the place only dropped, the failing cell's next poll
/// registered it again for the same (oldest) due slot, so it was first in
/// line once more and each freed slot went to it, and idled, for a poll.
#[test]
fn a_forfeited_cell_rejoins_behind_every_other_waiter() {
    let ledger = VerifyAdmissionLedger::default();
    let now = Instant::now();
    let VerifyVerdict::Admit(broken) = ledger.admit(
        &req(POOL_A, "ns/broken", "ns/broken", due(0)),
        &empty(),
        cap(1),
        now,
    ) else {
        panic!("the only cell takes the free slot");
    };
    broken.forfeit();
    assert_eq!(
        ledger.waiting_cells_for_test(POOL_A),
        ["ns/broken"],
        "it is still queued, at the back"
    );

    // A healthy cell queues behind a full pool, due LATER than the broken one.
    let full = observed(1, 0, &["ns/running"]);
    let v = ledger.admit(
        &req(POOL_A, "ns/healthy", "ns/healthy", due(10)),
        &full,
        cap(1),
        now,
    );
    assert!(
        matches!(v, VerifyVerdict::Queue { ahead: 0, .. }),
        "nothing is ahead of the healthy cell: {v:?}"
    );

    // The slot frees and the BROKEN cell polls first, for its old due slot.
    // It must not take the slot from the healthy cell.
    let freed = observed(0, 0, &["ns/running"]);
    let v = ledger.admit(
        &req(POOL_A, "ns/broken", "ns/broken", due(0)),
        &freed,
        cap(1),
        now,
    );
    assert!(
        matches!(v, VerifyVerdict::Queue { live: 0, ahead: 1 }),
        "the forfeited cell waits behind the healthy one: {v:?}"
    );
    let VerifyVerdict::Admit(healthy) = ledger.admit(
        &req(POOL_A, "ns/healthy", "ns/healthy", due(10)),
        &freed,
        cap(1),
        now,
    ) else {
        panic!("the healthy cell takes the freed slot");
    };
    healthy.created();

    // With nobody else waiting, the forfeited cell gets its turn again (the
    // healthy cell's verify has finished: the LIST shows its terminal Job),
    // and once its Job is created it is an ordinary cell the next time it
    // queues.
    let freed = observed(0, 0, &["ns/running", "ns/healthy"]);
    let VerifyVerdict::Admit(retry) = ledger.admit(
        &req(POOL_A, "ns/broken", "ns/broken", due(0)),
        &freed,
        cap(1),
        now,
    ) else {
        panic!("the forfeited cell is admitted when no one else waits");
    };
    retry.created();
    assert!(ledger.waiting_cells_for_test(POOL_A).is_empty());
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
