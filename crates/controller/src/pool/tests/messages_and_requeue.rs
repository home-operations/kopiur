use super::*;

// --- the park / heal messages -------------------------------------------

#[test]
fn the_park_message_names_the_repository_the_counts_and_the_restore_rule() {
    let msg = waiting_for_slot_message("Repository", "backups/nas", 2, 2, repo_cap(2));
    assert!(msg.contains("Repository backups/nas"), "{msg}");
    assert!(msg.contains("2/2 jobs running"), "{msg}");
    assert!(msg.contains("restores are never held"), "{msg}");
}

#[test]
fn the_park_message_omits_the_global_clause_when_there_is_no_global_cap() {
    let msg = waiting_for_slot_message("Repository", "backups/nas", 2, 9, repo_cap(2));
    assert!(!msg.contains("global"), "{msg}");
}

#[test]
fn the_park_message_includes_the_global_clause_when_a_backstop_is_set() {
    let caps = PoolCaps {
        repo: nz(2),
        global: nz(4),
    };
    let msg = waiting_for_slot_message("ClusterRepository", "nas", 2, 4, caps);
    assert!(msg.contains("(global 4/4)"), "{msg}");
}

#[test]
fn a_repository_parked_only_by_the_backstop_reports_an_unlimited_denominator() {
    // Quoting a per-repo denominator here would be a lie: this repository
    // set no cap of its own, the cluster backstop held the run.
    let msg = waiting_for_slot_message("Repository", "backups/nas", 1, 3, global_cap(3));
    assert!(msg.contains("1/unlimited jobs running"), "{msg}");
    assert!(msg.contains("(global 3/3)"), "{msg}");
}

// --- requeue determinism ------------------------------------------------

#[test]
fn the_parked_requeue_is_deterministic_per_object() {
    // HA-safe: a failover must not reshuffle the queue's wake-up schedule.
    let a = pool_wait_requeue("Snapshot", Some("apps"), "db-1");
    let b = pool_wait_requeue("Snapshot", Some("apps"), "db-1");
    assert_eq!(a, b);
}

#[test]
fn the_parked_requeue_lands_in_the_jitter_window() {
    for name in ["db-1", "db-2", "db-3", "web", "a-very-long-snapshot-name"] {
        let d = pool_wait_requeue("Snapshot", Some("apps"), name);
        assert!(d >= POOL_WAIT_REQUEUE, "{name}: {d:?}");
        assert!(d < POOL_WAIT_REQUEUE * 2, "{name}: {d:?}");
    }
}

#[test]
fn different_objects_get_different_offsets() {
    // The whole point: a queue that became eligible together must not wake
    // together. Not every pair need differ, but the spread must be real.
    let offsets: std::collections::BTreeSet<_> = (0..20)
        .map(|i| pool_wait_requeue("Snapshot", Some("apps"), &format!("db-{i}")))
        .collect();
    assert!(offsets.len() > 5, "requeues barely spread: {offsets:?}");
}

#[test]
fn the_requeue_seed_distinguishes_kind_and_namespace() {
    // A `Snapshot` and a `RepositoryReplication` of one name in one
    // namespace are different objects and must not be scheduled as if they
    // were the same. Asserted over a BATCH, not a single pair: the window
    // has only 30 whole-second buckets, so any two given seeds collide
    // ~3% of the time and a per-pair `assert_ne!` would be a coin flip.
    let names = ["nightly", "hourly", "weekly", "db", "media", "photos"];
    let differing_kind = names
        .iter()
        .filter(|n| {
            pool_wait_requeue("Snapshot", Some("apps"), n)
                != pool_wait_requeue("RepositoryReplication", Some("apps"), n)
        })
        .count();
    assert!(
        differing_kind >= names.len() - 1,
        "the kind must be part of the seed, got {differing_kind}/{} differing",
        names.len()
    );
    let differing_ns = names
        .iter()
        .filter(|n| {
            pool_wait_requeue("Snapshot", Some("apps"), n)
                != pool_wait_requeue("Snapshot", Some("other"), n)
        })
        .count();
    assert!(
        differing_ns >= names.len() - 1,
        "the namespace must be part of the seed, got {differing_ns}/{} differing",
        names.len()
    );
}

#[test]
fn the_messages_are_free_of_volatile_content() {
    // Stable bytes while parked: a second identical pass must produce a
    // byte-identical condition, or the status patch re-triggers the watch.
    let caps = repo_cap(2);
    assert_eq!(
        waiting_for_slot_message("Repository", "backups/nas", 2, 2, caps),
        waiting_for_slot_message("Repository", "backups/nas", 2, 2, caps),
    );
    assert_eq!(
        slot_acquired_message("Repository", "backups/nas"),
        slot_acquired_message("Repository", "backups/nas"),
    );
}
