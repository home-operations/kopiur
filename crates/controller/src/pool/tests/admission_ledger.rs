use super::*;

#[test]
fn the_second_simultaneous_backup_parks_on_the_first_ones_reservation() {
    // THE REGRESSION. Both reconciles LIST an empty pool (the first one's Job
    // does not exist yet); without the ledger both would see `0 < 1` and both
    // would launch against a `maxConcurrentJobs: 1` repository.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let first = admit_backup(&ledger, POOL_A, "ns/one", &empty(), caps);
    assert!(is_admit(&first));
    assert_eq!(
        park_counts(&admit_backup(&ledger, POOL_A, "ns/two", &empty(), caps)),
        // The park names the EFFECTIVE count: 0 observed + 1 reserved.
        Some((1, 1)),
    );
}

#[test]
fn releasing_the_reservation_frees_the_slot_again() {
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let first = admit_backup(&ledger, POOL_A, "ns/one", &empty(), caps);
    assert!(is_admit(&first));
    assert_eq!(ledger.outstanding().len(), 1);
    drop(first);
    // The map entry is pruned, not left as an empty set.
    assert!(ledger.outstanding().is_empty());
    assert!(is_admit(&admit_backup(
        &ledger,
        POOL_A,
        "ns/two",
        &empty(),
        caps
    )));
}

#[test]
fn a_park_reserves_nothing() {
    // A parked run holds no resources — that is the whole design — and a
    // reservation is a resource. If a park left one behind, a full pool
    // would never drain.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let observed = ObservedPool {
        repo_live: 1,
        global_live: 1,
        seen: ["ns/running".to_string()].into_iter().collect(),
    };
    assert!(!is_admit(&admit_backup(
        &ledger, POOL_A, "ns/two", &observed, caps
    )));
    assert!(ledger.outstanding().is_empty());
}

#[test]
fn re_reserving_one_run_is_idempotent() {
    // The reservation is keyed on the JOB, so a run that somehow reaches the
    // gate twice charges its repository once — never twice, which would park
    // the pool one slot early.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(2);
    let a = admit_backup(&ledger, POOL_A, "ns/one", &empty(), caps);
    let b = admit_backup(&ledger, POOL_A, "ns/one", &empty(), caps);
    assert!(is_admit(&a) && is_admit(&b));
    let outstanding = ledger.outstanding();
    assert_eq!(outstanding[POOL_A].len(), 1);
    // A third, DIFFERENT run still fits under the cap of 2 — it would not if
    // the two reserves for `ns/one` had each charged a slot.
    let third = admit_backup(&ledger, POOL_A, "ns/two", &empty(), caps);
    assert!(is_admit(&third));
}

#[test]
fn a_reservation_whose_job_is_now_visible_is_not_counted_twice() {
    // The dedupe. Once the Job exists the observation counts it; adding the
    // reservation on top would charge one run two slots and park a
    // `maxConcurrentJobs: 2` repository after a single backup.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(2);
    let held = admit_backup(&ledger, POOL_A, "ns/one", &empty(), caps);
    assert!(is_admit(&held));
    let observed = ObservedPool {
        repo_live: 1,
        global_live: 1,
        seen: ["ns/one".to_string()].into_iter().collect(),
    };
    // BOUND, not a temporary: a verdict dropped at the end of its statement
    // releases its reservation immediately, which would make the assertion
    // below pass for the wrong reason.
    let second = admit_backup(&ledger, POOL_A, "ns/two", &observed, caps);
    assert!(is_admit(&second));
    // ...and the spent reservation was swept, not merely ignored.
    let outstanding = ledger.outstanding();
    assert_eq!(
        outstanding[POOL_A],
        ["ns/two".to_string()].into_iter().collect::<BTreeSet<_>>(),
    );
}

#[test]
fn a_reservation_whose_job_finished_is_swept_even_though_it_is_not_live() {
    // The leak backstop: a Job that ran to completion is `seen` but not
    // counted, so a reservation still standing for it must be dropped or the
    // repository would be short one slot until the guard dropped.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let held = admit_backup(&ledger, POOL_A, "ns/one", &empty(), caps);
    assert!(is_admit(&held));
    // The Job exists and has COMPLETED: zero live, but `seen`.
    let observed = ObservedPool {
        repo_live: 0,
        global_live: 0,
        seen: ["ns/one".to_string()].into_iter().collect(),
    };
    let second = admit_backup(&ledger, POOL_A, "ns/two", &observed, caps);
    assert!(is_admit(&second));
    let outstanding = ledger.outstanding();
    assert_eq!(
        outstanding[POOL_A],
        ["ns/two".to_string()].into_iter().collect::<BTreeSet<_>>(),
    );
}

#[test]
fn a_reservation_in_one_pool_does_not_park_another_repository() {
    // The per-repository cap is per-repository: `repo_live` only sees this
    // pool key's reservations.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let a = admit_backup(&ledger, POOL_A, "ns/a", &empty(), caps);
    let b = admit_backup(&ledger, POOL_B, "ns/b", &empty(), caps);
    assert!(is_admit(&a) && is_admit(&b));
}

#[test]
fn reservations_across_repositories_add_up_for_the_global_backstop() {
    // The `the_env_backstop_serializes_across_repositories` scenario: two
    // UNCAPPED repositories under `KOPIUR_MAX_CONCURRENT_JOBS=1`. The second
    // run must see the first's reservation even though it is in another pool.
    let ledger = AdmissionLedger::default();
    let caps = global_cap(1);
    let first = admit_backup(&ledger, POOL_A, "ns/a", &empty(), caps);
    assert!(is_admit(&first));
    assert_eq!(
        park_counts(&admit_backup(&ledger, POOL_B, "ns/b", &empty(), caps)),
        // No per-repo reservation in POOL_B, but one globally.
        Some((0, 1)),
    );
}
