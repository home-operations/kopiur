use super::*;

// --- the restore reservation (THE P1) ------------------------------------

#[test]
fn a_restore_reserves_even_though_it_is_never_parked() {
    // THE REGRESSION. A restore that reserved nothing was invisible between
    // its own admission and its Job appearing in a LIST; a backup
    // reconciling in that window saw spare capacity and launched beside it.
    let ledger = AdmissionLedger::default();
    let held = ledger.admit(POOL_A, "ns/r", &empty(), PoolClass::Restore, repo_cap(1));
    assert!(is_admit(&held));
    assert_eq!(
        ledger.outstanding()[POOL_A],
        ["ns/r".to_string()].into_iter().collect::<BTreeSet<_>>(),
    );
}

#[test]
fn a_concurrent_backup_parks_on_an_in_flight_restores_reservation() {
    // The P1's exact shape, in the ledger: cap 1, a restore admitted a
    // moment ago whose Job the LIST cannot see yet, and a backup arriving
    // into that window. It must PARK — and the park must name the
    // effective count (0 observed + 1 reserved).
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let restore = ledger.admit(POOL_A, "ns/r", &empty(), PoolClass::Restore, caps);
    assert!(is_admit(&restore));
    assert_eq!(
        park_counts(&admit_backup(&ledger, POOL_A, "ns/b", &empty(), caps)),
        Some((1, 1)),
    );
    // ...and the same holds for the other parkable class.
    assert_eq!(
        park_counts(&ledger.admit(POOL_A, "ns/rp", &empty(), PoolClass::Replication, caps)),
        Some((1, 1)),
    );
}

#[test]
fn a_restores_reservation_counts_toward_the_global_backstop_too() {
    // A restore on ANOTHER repository must still hold the cluster-wide
    // backstop — the backstop's whole job is to be repository-blind.
    let ledger = AdmissionLedger::default();
    let caps = global_cap(1);
    let restore = ledger.admit(POOL_B, "ns/r", &empty(), PoolClass::Restore, caps);
    assert!(is_admit(&restore));
    assert_eq!(
        park_counts(&admit_backup(&ledger, POOL_A, "ns/b", &empty(), caps)),
        Some((0, 1)),
    );
}

#[test]
fn a_restore_still_admits_at_and_over_the_cap_with_reservations_outstanding() {
    // Reserving must NOT have made restores parkable. Pile the pool full of
    // outstanding reservations AND observed live Jobs; every restore still
    // gets in, and each one adds its own reservation on top.
    let ledger = AdmissionLedger::default();
    let caps = PoolCaps {
        repo: nz(1),
        global: nz(1),
    };
    let backup = admit_backup(&ledger, POOL_A, "ns/b", &empty(), caps);
    assert!(is_admit(&backup));
    let observed = ObservedPool {
        repo_live: 9,
        global_live: 9,
        seen: BTreeSet::new(),
    };
    let mut restores = Vec::new();
    for i in 0..3 {
        let v = ledger.admit(
            POOL_A,
            &format!("ns/r-{i}"),
            &observed,
            PoolClass::Restore,
            caps,
        );
        assert!(is_admit(&v), "restore {i} must be admitted over the cap");
        restores.push(v);
    }
    assert_eq!(ledger.outstanding()[POOL_A].len(), 4);
    drop(restores);
    drop(backup);
    assert!(ledger.outstanding().is_empty());
}

#[test]
fn a_restores_reservation_is_released_by_its_guard() {
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let restore = ledger.admit(POOL_A, "ns/r", &empty(), PoolClass::Restore, caps);
    assert!(is_admit(&restore));
    drop(restore);
    assert!(ledger.outstanding().is_empty());
    // The slot the restore was holding is available to a backup again.
    assert!(is_admit(&admit_backup(
        &ledger,
        POOL_A,
        "ns/b",
        &empty(),
        caps
    )));
}

#[test]
fn a_restores_reservation_is_swept_once_its_job_is_observed() {
    // The dedupe applies to restores exactly as it does to backups: once the
    // Job exists the observation counts it, and adding the reservation on
    // top would charge one restore two slots.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(2);
    // BOUND, not a temporary: a dropped verdict would release its
    // reservation immediately and pass this for the wrong reason.
    let restore = ledger.admit(POOL_A, "ns/r", &empty(), PoolClass::Restore, caps);
    assert!(is_admit(&restore));
    let observed = ObservedPool {
        repo_live: 1,
        global_live: 1,
        seen: ["ns/r".to_string()].into_iter().collect(),
    };
    let backup = admit_backup(&ledger, POOL_A, "ns/b", &observed, caps);
    assert!(is_admit(&backup), "1 observed + 1 reserved < cap 2");
    assert_eq!(
        ledger.outstanding()[POOL_A],
        ["ns/b".to_string()].into_iter().collect::<BTreeSet<_>>(),
    );
}

#[test]
fn a_restores_reservation_is_swept_when_its_job_reaches_a_terminal_state() {
    // The leak backstop for the unconditional path: a Job that ran to
    // completion is `seen` but not counted, so a restore reservation still
    // standing for it must be dropped or the repository stays short a slot
    // until the guard drops.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let restore = ledger.admit(POOL_A, "ns/r", &empty(), PoolClass::Restore, caps);
    assert!(is_admit(&restore));
    let observed = ObservedPool {
        repo_live: 0,
        global_live: 0,
        seen: ["ns/r".to_string()].into_iter().collect(),
    };
    let backup = admit_backup(&ledger, POOL_A, "ns/b", &observed, caps);
    assert!(is_admit(&backup));
    assert_eq!(
        ledger.outstanding()[POOL_A],
        ["ns/b".to_string()].into_iter().collect::<BTreeSet<_>>(),
    );
}

#[test]
fn the_unconditional_reserve_matches_what_the_class_dispatch_records() {
    // Two entry points, ONE reservation shape (`insert_reservation`). If
    // they ever drifted on the key, the restore path's reservation would be
    // unmatchable by the sweep — held until its guard dropped.
    let via_class = AdmissionLedger::default();
    let held = via_class.admit(POOL_A, "ns/r", &empty(), PoolClass::Restore, repo_cap(1));
    assert!(is_admit(&held));

    let via_reserve = AdmissionLedger::default();
    let guard = via_reserve.reserve(POOL_A, "ns/r", &empty(), repo_cap(1));
    assert_eq!(via_class.outstanding(), via_reserve.outstanding());
    drop(guard);
    assert!(via_reserve.outstanding().is_empty());
}

#[test]
fn the_unconditional_reserve_sweeps_spent_reservations_first() {
    // `reserve` skips the verdict, not the housekeeping: a restore arriving
    // after an earlier run's Job became visible must not leave that run's
    // spent promise charged to the repository.
    let ledger = AdmissionLedger::default();
    let spent = admit_backup(&ledger, POOL_A, "ns/b", &empty(), repo_cap(2));
    assert!(is_admit(&spent));
    let observed = ObservedPool {
        repo_live: 1,
        global_live: 1,
        seen: ["ns/b".to_string()].into_iter().collect(),
    };
    let guard = ledger.reserve(POOL_A, "ns/r", &observed, repo_cap(1));
    assert_eq!(
        ledger.outstanding()[POOL_A],
        ["ns/r".to_string()].into_iter().collect::<BTreeSet<_>>(),
    );
    drop((spent, guard));
}

#[test]
fn a_replication_reserves_like_a_backup() {
    // Both parkable classes compete for the same budget, so both must hold
    // the window between the decision and the Job.
    let ledger = AdmissionLedger::default();
    let caps = repo_cap(1);
    let held = ledger.admit(POOL_A, "ns/repl", &empty(), PoolClass::Replication, caps);
    assert!(is_admit(&held));
    assert!(!is_admit(&admit_backup(
        &ledger,
        POOL_A,
        "ns/backup",
        &empty(),
        caps
    )));
}

#[test]
fn every_admitted_pool_class_reserves_parkable_or_not() {
    // Parkability and countability are INDEPENDENT: `PARKABLE` /
    // `NEVER_PARKED` decides whether the gate may hold a class, and this
    // decides whether an admitted one occupies its slot from the instant of
    // the decision. Every class does — including the never-parked one,
    // whose exemption from the first question was once wrongly read as an
    // exemption from the second (the P1). The ledger's exhaustive `match`
    // means a new class cannot compile past it undecided.
    for c in ALL_CLASSES {
        let ledger = AdmissionLedger::default();
        let verdict = ledger.admit(POOL_A, "ns/x", &empty(), *c, repo_cap(1));
        assert!(is_admit(&verdict), "{c:?} at an empty pool must admit");
        assert_eq!(
            ledger.outstanding().get(POOL_A),
            Some(&["ns/x".to_string()].into_iter().collect::<BTreeSet<_>>()),
            "{c:?} must occupy its slot from the instant it is admitted",
        );
        // ...and the reservation really is what a SECOND run at cap 1 sees.
        assert!(
            !is_admit(&admit_backup(
                &ledger,
                POOL_A,
                "ns/next",
                &empty(),
                repo_cap(1)
            )),
            "{c:?}'s reservation must park a concurrent backup at cap 1",
        );
    }
}
