use super::*;

fn assert_all_classes(c: PoolClass) {
    match c {
        PoolClass::Backup => assert_eq!(ALL_CLASSES[0], c),
        PoolClass::Replication => assert_eq!(ALL_CLASSES[1], c),
        PoolClass::Restore => assert_eq!(ALL_CLASSES[2], c),
    }
}

#[test]
fn every_pool_class_is_partitioned_as_parkable_or_never_parked() {
    assert_eq!(
        ALL_CLASSES.len(),
        3,
        "ALL_CLASSES and the destructure must stay in step"
    );
    for c in ALL_CLASSES {
        assert_all_classes(*c);
        assert!(
            PARKABLE.contains(c) ^ NEVER_PARKED.contains(c),
            "{c:?} must be in exactly one partition"
        );
    }
    assert_eq!(ALL_CLASSES.len(), PARKABLE.len() + NEVER_PARKED.len());
}

#[test]
fn an_uncapped_pool_admits_every_class_at_any_count() {
    // The default install: nothing is set, so nothing is ever held —
    // whatever the (never-counted, hence always 0) live numbers say.
    for c in ALL_CLASSES {
        assert_eq!(
            pool_verdict(*c, 0, 0, PoolCaps::default()),
            PoolVerdict::Admit,
            "{c:?}"
        );
        // Even fed absurd counts, an uncapped pool cannot park.
        assert_eq!(
            pool_verdict(*c, 999, 999, PoolCaps::default()),
            PoolVerdict::Admit,
            "{c:?}"
        );
    }
    assert!(PoolCaps::default().is_uncapped());
}

#[test]
fn a_restore_is_admitted_at_and_over_every_cap() {
    // The guarantee the whole feature is sold on: a recovery never queues.
    for caps in [
        repo_cap(1),
        global_cap(1),
        PoolCaps {
            repo: nz(1),
            global: nz(1),
        },
    ] {
        for (repo_live, global_live) in [(1, 1), (5, 5), (100, 100)] {
            assert_eq!(
                pool_verdict(PoolClass::Restore, repo_live, global_live, caps),
                PoolVerdict::Admit,
                "{caps:?} at {repo_live}/{global_live}"
            );
        }
    }
}

#[test]
fn a_parkable_class_parks_at_the_repository_cap() {
    for c in PARKABLE {
        assert_eq!(
            pool_verdict(*c, 2, 2, repo_cap(2)),
            PoolVerdict::Park {
                repo_live: 2,
                global_live: 2
            },
            "{c:?}"
        );
    }
}

#[test]
fn a_parkable_class_parks_on_the_global_cap_alone() {
    // No per-repository cap at all: the cluster-operator backstop is
    // sufficient on its own.
    for c in PARKABLE {
        assert_eq!(
            pool_verdict(*c, 0, 3, global_cap(3)),
            PoolVerdict::Park {
                repo_live: 0,
                global_live: 3
            },
            "{c:?}"
        );
    }
}

#[test]
fn the_two_caps_are_independent() {
    let caps = PoolCaps {
        repo: nz(2),
        global: nz(5),
    };
    // Repo cap met, global far from it ⇒ park.
    assert!(matches!(
        pool_verdict(PoolClass::Backup, 2, 2, caps),
        PoolVerdict::Park { .. }
    ));
    // Global cap met, repo far from it ⇒ park.
    assert!(matches!(
        pool_verdict(PoolClass::Backup, 0, 5, caps),
        PoolVerdict::Park { .. }
    ));
    // Neither met ⇒ admit.
    assert_eq!(
        pool_verdict(PoolClass::Backup, 1, 4, caps),
        PoolVerdict::Admit
    );
}

#[test]
fn the_boundary_is_at_the_cap_not_past_it() {
    // `live == cap` is FULL (the cap is a ceiling on concurrent Jobs, and
    // the run asking would be the cap+1'th). `live == cap - 1` has room.
    assert!(matches!(
        pool_verdict(PoolClass::Backup, 3, 0, repo_cap(3)),
        PoolVerdict::Park { .. }
    ));
    assert_eq!(
        pool_verdict(PoolClass::Backup, 2, 0, repo_cap(3)),
        PoolVerdict::Admit
    );
    // And over the cap (a race admitted two at once) still parks.
    assert!(matches!(
        pool_verdict(PoolClass::Backup, 4, 0, repo_cap(3)),
        PoolVerdict::Park { .. }
    ));
}

#[test]
fn a_park_carries_the_counts_that_produced_it() {
    // The message names these numbers, so they must be the OBSERVED ones,
    // not re-derived later from a second (moved) view of the cluster.
    assert_eq!(
        pool_verdict(PoolClass::Replication, 7, 9, repo_cap(3)),
        PoolVerdict::Park {
            repo_live: 7,
            global_live: 9
        }
    );
}
