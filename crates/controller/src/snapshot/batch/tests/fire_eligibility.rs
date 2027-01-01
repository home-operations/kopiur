use super::*;

#[test]
fn fireable_members_excludes_covered_uids() {
    let pending = vec![member("a", 1), member("b", 2), member("c", 3)];
    let covered = HashSet::from(["b".to_string()]);
    let fireable = fireable_members(pending, &covered);
    let uids: Vec<&str> = fireable.iter().map(|m| m.uid.as_str()).collect();
    assert_eq!(uids, vec!["a", "c"]);
}

// --- fire_eligible (the exclusive FIRE set; count stays inclusive) --------

/// A `PendingMember` with every fire-eligibility-relevant flag set explicitly.
#[allow(clippy::too_many_arguments)]
fn fmember(
    uid: &str,
    ns: &str,
    secs: i64,
    external: bool,
    pinned: bool,
    schedule_owned: bool,
) -> PendingMember {
    PendingMember {
        namespace: ns.into(),
        name: uid.into(),
        uid: uid.into(),
        snapshot_id: format!("k-{uid}"),
        anchor: SnapshotAnchor::default(),
        owned_elsewhere: Vec::new(),
        external,
        deletion_timestamp: chrono::DateTime::from_timestamp(secs, 0).unwrap(),
        pinned,
        schedule_owned,
    }
}

/// A shared empty `HashSet<String>` with `'static` lifetime, for the
/// `unreadable_namespaces` default in [`fire_cx`] (a fn can't return a borrow
/// of a set it creates locally).
fn empty_ns_set() -> &'static HashSet<String> {
    static EMPTY: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(HashSet::new)
}

/// A `FireEligibility` with benign defaults: no breaker (threshold 0), no
/// ack, `Delete` ns policy, nothing terminating, nothing unreadable, schedule
/// synced. Each test perturbs exactly the axis it exercises.
fn fire_cx<'a>(self_uid: &'a str, terminating: &'a HashSet<String>) -> FireEligibility<'a> {
    FireEligibility {
        self_uid,
        threshold: 0,
        ack: None,
        on_namespace_delete: NamespaceDeletePolicy::Delete,
        terminating_namespaces: terminating,
        unreadable_namespaces: empty_ns_set(),
        schedule_synced: true,
    }
}

/// The member UIDs of a FIRE set, sorted (set-identity, order-independent).
fn sorted_uids(members: Vec<PendingMember>) -> Vec<String> {
    let mut u: Vec<String> = members.into_iter().map(|m| m.uid).collect();
    u.sort();
    u
}

#[test]
fn fire_eligible_excludes_held_externals_when_breaker_tripping() {
    // THE flagship counterexample (CRITICAL-1): a breaker-exempt trigger — an
    // operator PRUNE (`self`) — fires while a wave of external deletions is
    // HELD. The held externals must NOT ride the prune's batch; only the
    // prune members and any acked externals do.
    let none = HashSet::new();
    let cx = FireEligibility {
        threshold: 2,
        ..fire_cx("self-prune", &none)
    };
    let pending = vec![
        fmember("self-prune", "media", 100, false, true, false), // trigger (prune)
        fmember("prune-peer", "media", 100, false, true, false), // another prune
        fmember("held-1", "media", 300, true, true, false),      // held external
        fmember("held-2", "media", 400, true, true, false),      // held external
    ];
    // unacked externals = 2 (held-1, held-2) >= threshold 2 ⇒ tripping.
    assert_eq!(unacked_breaker_count(&pending, None), 2);
    assert_eq!(
        sorted_uids(fire_eligible(pending, &cx)),
        vec!["prune-peer", "self-prune"],
        "held externals must be excluded; prune members included"
    );
}

#[test]
fn fire_eligible_includes_acked_externals_excludes_newer_unacked() {
    // Stale-ack-inertia (CRITICAL-1): an ACKED older wave (its member is the
    // trigger) must not drain a NEWER unacked wave. ack at t=200 releases the
    // <=200 members; the >200 members are still held (>= threshold).
    let none = HashSet::new();
    let ack = chrono::DateTime::from_timestamp(200, 0);
    let cx = FireEligibility {
        threshold: 2,
        ack,
        ..fire_cx("acked-self", &none)
    };
    let pending = vec![
        fmember("acked-self", "media", 100, true, true, false), // acked (<=200), trigger
        fmember("acked-peer", "media", 200, true, true, false), // acked (<=200)
        fmember("newer-1", "media", 300, true, true, false),    // unacked (>200)
        fmember("newer-2", "media", 400, true, true, false),    // unacked (>200)
    ];
    assert_eq!(unacked_breaker_count(&pending, ack), 2); // newer-1, newer-2
    assert_eq!(
        sorted_uids(fire_eligible(pending, &cx)),
        vec!["acked-peer", "acked-self"],
        "acked members fire; newer unacked wave excluded"
    );
}

#[test]
fn fire_eligible_no_breaker_exclusion_below_threshold_or_disabled() {
    let none = HashSet::new();
    let pending = || {
        vec![
            fmember("self", "media", 100, true, true, false),
            fmember("peer", "media", 200, true, true, false),
        ]
    };
    // Below threshold (2 < 5): nothing excluded.
    let below = FireEligibility {
        threshold: 5,
        ..fire_cx("self", &none)
    };
    assert_eq!(fire_eligible(pending(), &below).len(), 2);
    // Threshold 0 (breaker disabled): nothing excluded, even at high count.
    let disabled = FireEligibility {
        threshold: 0,
        ..fire_cx("self", &none)
    };
    assert_eq!(fire_eligible(pending(), &disabled).len(), 2);
}

#[test]
fn fire_eligible_excludes_unpinned_peers_keeps_unpinned_self() {
    // IMPORTANT-4: an unpinned PEER (matches every key in the count) must not
    // ride this repo's batch; the unpinned SELF (its live resolution IS this
    // repo) always does.
    let none = HashSet::new();
    let cx = fire_cx("self", &none);
    let pending = vec![
        fmember("self", "media", 100, true, false, false), // unpinned trigger
        fmember("pinned-peer", "media", 100, true, true, false),
        fmember("unpinned-peer", "media", 100, true, false, false),
    ];
    assert_eq!(
        sorted_uids(fire_eligible(pending, &cx)),
        vec!["pinned-peer", "self"]
    );
}

#[test]
fn fire_eligible_excludes_terminating_orphan_peer_only() {
    // IMPORTANT-2: a peer in a TERMINATING namespace is fireable only under
    // `onNamespaceDelete: Delete`; under `Orphan` it is excluded (it plans
    // OrphanSnapshot on its own reconcile). A non-terminating peer is always in.
    let terminating: HashSet<String> = HashSet::from(["dying".to_string()]);
    let pending = || {
        vec![
            fmember("self", "live", 100, true, true, false),
            fmember("term-peer", "dying", 100, true, true, false),
            fmember("live-peer", "live", 100, true, true, false),
        ]
    };
    // Orphan: the terminating peer is dropped.
    let orphan = FireEligibility {
        on_namespace_delete: NamespaceDeletePolicy::Orphan,
        ..fire_cx("self", &terminating)
    };
    assert_eq!(
        sorted_uids(fire_eligible(pending(), &orphan)),
        vec!["live-peer", "self"]
    );
    // Delete: the terminating peer cascades and IS fireable.
    let delete = FireEligibility {
        on_namespace_delete: NamespaceDeletePolicy::Delete,
        ..fire_cx("self", &terminating)
    };
    assert_eq!(fire_eligible(pending(), &delete).len(), 3);
}

#[test]
fn fire_eligible_excludes_unreadable_namespace_peer_even_under_delete() {
    // C1: a peer whose namespace could NOT be read (an `Err` from
    // `namespace_is_terminating`) is EXCLUDED from the fire set even under
    // `onNamespaceDelete: Delete` — an unconfirmed terminating state must never
    // authorize a peer's destructive delete. HEAD merged `Err` into the single
    // `terminating` set, so under `Delete` such a peer WOULD have fired and
    // deleted retain-promised kopia data in a namespace that is NOT terminating.
    // The triggering self bypasses the exclusion (its finalizer path resolved
    // authoritatively); a CONFIRMED-terminating peer under Delete still fires.
    let unreadable: HashSet<String> = HashSet::from(["unreadable".to_string()]);
    // The caller feeds `confirmed ∪ unreadable` as `terminating_namespaces`
    // (here a separate CONFIRMED-terminating namespace "dying" joins the union).
    let all: HashSet<String> = ["unreadable".to_string(), "dying".to_string()]
        .into_iter()
        .collect();
    let cx = FireEligibility {
        on_namespace_delete: NamespaceDeletePolicy::Delete,
        unreadable_namespaces: &unreadable,
        ..fire_cx("self", &all)
    };
    let pending = vec![
        fmember("self", "unreadable", 100, true, true, false), // trigger in unreadable ns
        fmember("unreadable-peer", "unreadable", 100, true, true, false),
        fmember("confirmed-peer", "dying", 100, true, true, false), // confirmed-terminating
        fmember("live-peer", "live", 100, true, true, false),
    ];
    assert_eq!(
        sorted_uids(fire_eligible(pending, &cx)),
        vec!["confirmed-peer", "live-peer", "self"],
        "the unreadable-namespace PEER is withheld; self bypass + confirmed-terminating \
             (Delete) + live peers fire"
    );
}

#[test]
fn fire_eligible_excludes_unreadable_namespace_orphan_peer() {
    // C1 (pre-existing protection preserved): an `Orphan` peer whose namespace
    // is unreadable is still excluded from fire. Both the readable check AND the
    // ns-Orphan exclusion (unreadable ∈ the `confirmed ∪ unreadable` union)
    // withhold it — belt-and-braces.
    let unreadable: HashSet<String> = HashSet::from(["unreadable".to_string()]);
    let all: HashSet<String> = unreadable.clone();
    let cx = FireEligibility {
        on_namespace_delete: NamespaceDeletePolicy::Orphan,
        unreadable_namespaces: &unreadable,
        ..fire_cx("self", &all)
    };
    let pending = vec![
        fmember("self", "live", 100, true, true, false),
        fmember(
            "unreadable-orphan-peer",
            "unreadable",
            100,
            true,
            true,
            false,
        ),
    ];
    assert_eq!(
        sorted_uids(fire_eligible(pending, &cx)),
        vec!["self"],
        "an Orphan peer in an unreadable namespace stays withheld"
    );
}

#[test]
fn fire_eligible_excludes_schedule_owned_external_peer_while_unsynced() {
    // IMPORTANT-3a: while the schedule store is unsynced, a schedule-owned
    // EXTERNAL peer is excluded (its owner lookup defaults to Alive). A
    // schedule-owned PRUNE peer is NOT excluded (prunes bypass the cascade
    // guard — retention must keep working during the startup window).
    let none = HashSet::new();
    let unsynced = FireEligibility {
        schedule_synced: false,
        ..fire_cx("self", &none)
    };
    let pending = vec![
        fmember("self", "media", 100, true, true, false),
        fmember("ext-owned", "media", 100, true, true, true), // external + schedule-owned
        fmember("prune-owned", "media", 100, false, true, true), // prune + schedule-owned
        fmember("ext-unowned", "media", 100, true, true, false),
    ];
    assert_eq!(
        sorted_uids(fire_eligible(pending, &unsynced)),
        vec!["ext-unowned", "prune-owned", "self"],
        "only the external schedule-owned peer is withheld while unsynced"
    );
}

#[test]
fn fire_eligible_synced_includes_schedule_owned_peer() {
    // Same shape, but synced: the schedule-owned external peer is now included
    // (its owner state is trustworthy).
    let none = HashSet::new();
    let cx = fire_cx("self", &none); // schedule_synced: true
    let pending = vec![
        fmember("self", "media", 100, true, true, false),
        fmember("ext-owned", "media", 100, true, true, true),
    ];
    assert_eq!(fire_eligible(pending, &cx).len(), 2);
}

#[test]
fn fire_eligible_always_keeps_the_trigger_even_if_it_would_be_excluded() {
    // The trigger is authoritatively authorized by the finalizer path; even a
    // pin-less, schedule-owned, terminating-Orphan, held-external SELF fires.
    let terminating: HashSet<String> = HashSet::from(["dying".to_string()]);
    let ack = None;
    let cx = FireEligibility {
        threshold: 1,
        ack,
        on_namespace_delete: NamespaceDeletePolicy::Orphan,
        schedule_synced: false,
        ..fire_cx("self", &terminating)
    };
    let pending = vec![
        fmember("self", "dying", 500, true, false, true), // every exclusion axis tripped
        fmember("peer", "dying", 500, true, false, true),
    ];
    assert_eq!(
        sorted_uids(fire_eligible(pending, &cx)),
        vec!["self"],
        "the trigger is never excluded; the peer is"
    );
}

#[test]
fn empty_schedule_list_proves_synced_decision() {
    assert!(empty_schedule_list_proves_synced(Some(0)), "empty ⇒ flip");
    assert!(
        !empty_schedule_list_proves_synced(Some(3)),
        "non-empty ⇒ no"
    );
    assert!(
        !empty_schedule_list_proves_synced(None),
        "LIST error ⇒ no (fail-safe)"
    );
}
