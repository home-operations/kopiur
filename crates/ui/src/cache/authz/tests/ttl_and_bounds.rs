//! Decision TTL, expiry and the size bound of the SAR cache.

use super::*;

// --- TTL ----------------------------------------------------------------

#[test]
fn a_fresh_decision_is_served_from_the_cache() {
    let (clock, _offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(60), 64, clock);
    let key = SarKey::new(&identity("ada", &[]), "list", "snapshots", None, None);

    assert_eq!(decisions.get(&key), None, "cold cache must miss");
    decisions.put(key.clone(), true);
    assert_eq!(decisions.get(&key), Some(true));
}

/// The whole point of the TTL: a revoked RoleBinding must stop mattering
/// within one window, so an entry past its TTL must miss and force a fresh
/// SAR.
#[test]
fn a_decision_expires_exactly_at_the_ttl() {
    let (clock, offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(60), 64, clock);
    let key = SarKey::new(&identity("ada", &[]), "list", "snapshots", None, None);
    decisions.put(key.clone(), true);

    offset.store(59_999, Ordering::SeqCst);
    assert_eq!(decisions.get(&key), Some(true), "still inside the window");

    offset.store(60_000, Ordering::SeqCst);
    assert_eq!(
        decisions.get(&key),
        None,
        "at exactly the TTL the decision is stale and must be re-asked",
    );
}

/// Denials expire too. A cached deny that outlived its TTL would lock a user
/// out of access they have just been granted.
#[test]
fn a_cached_denial_also_expires() {
    let (clock, offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(30), 64, clock);
    let key = SarKey::new(&identity("ada", &[]), "list", "snapshots", None, None);

    decisions.put(key.clone(), false);
    assert_eq!(
        decisions.get(&key),
        Some(false),
        "denials are cached, not just allows — an uncached deny is an amplification lever",
    );

    offset.store(30_001, Ordering::SeqCst);
    assert_eq!(decisions.get(&key), None);
}

/// An expired entry must not sit in the map forever: the key includes the
/// username, so a process that never evicted would grow with every distinct
/// caller.
#[test]
fn an_expired_entry_is_evicted_on_read() {
    let (clock, offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(10), 64, clock);
    let key = SarKey::new(&identity("ada", &[]), "list", "snapshots", None, None);
    decisions.put(key.clone(), true);

    offset.store(10_001, Ordering::SeqCst);
    assert_eq!(decisions.get(&key), None);
    assert!(
        decisions.lock().is_empty(),
        "a stale entry must be dropped, not merely ignored",
    );
}

// --- bounding ------------------------------------------------------------

/// A distinct key per user, so the map grows with logins. Without a size
/// bound this is an unbounded leak in a process that runs for months.
#[test]
fn the_cache_never_exceeds_its_size_bound() {
    let (clock, _offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(3600), 4, clock);

    for i in 0..50 {
        let user = format!("user-{i}");
        decisions.put(
            SarKey::new(&identity(&user, &[]), "list", "snapshots", None, None),
            true,
        );
        assert!(
            decisions.len() <= 4,
            "cache grew past its bound at insert {i}: {}",
            decisions.len(),
        );
    }
}

/// Eviction drops the OLDEST-stored entry, which — because a read never
/// refreshes `stored_at` — is also the one closest to expiring.
#[test]
fn eviction_discards_the_oldest_entry_first() {
    let (clock, offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(3600), 2, clock);

    let oldest = SarKey::new(&identity("first", &[]), "list", "snapshots", None, None);
    decisions.put(oldest.clone(), true);

    offset.store(1_000, Ordering::SeqCst);
    let newer = SarKey::new(&identity("second", &[]), "list", "snapshots", None, None);
    decisions.put(newer.clone(), true);

    // Inserting a third with size 2 must evict `oldest`, not `newer`.
    offset.store(2_000, Ordering::SeqCst);
    let newest = SarKey::new(&identity("third", &[]), "list", "snapshots", None, None);
    decisions.put(newest.clone(), true);

    assert_eq!(decisions.get(&oldest), None, "the oldest entry is evicted");
    assert_eq!(decisions.get(&newer), Some(true));
    assert_eq!(decisions.get(&newest), Some(true));
}

/// Expired entries are swept on insert, not only on read. Without this a
/// cache whose keys are never read again — the normal case for a user who
/// logged off — would hold them until eviction pressure alone removed them,
/// and would evict LIVE entries to make room for new ones.
#[test]
fn insert_sweeps_expired_entries_before_evicting_live_ones() {
    let (clock, offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(60), 4, clock);

    for i in 0..4 {
        decisions.put(
            SarKey::new(
                &identity(&format!("gone-{i}"), &[]),
                "list",
                "snapshots",
                None,
                None,
            ),
            true,
        );
    }
    assert_eq!(decisions.len(), 4);

    // Everything ages out, then one fresh insert arrives.
    offset.store(60_001, Ordering::SeqCst);
    let fresh = SarKey::new(&identity("here", &[]), "list", "snapshots", None, None);
    decisions.put(fresh.clone(), true);

    assert_eq!(
        decisions.len(),
        1,
        "the four expired entries must be swept, leaving only the fresh one",
    );
    assert_eq!(decisions.get(&fresh), Some(true));
}

/// A size of zero disables the cache rather than meaning "one". Every
/// question then re-asks the apiserver: slow, but never stale and never
/// unbounded.
#[test]
fn a_zero_size_disables_caching() {
    let (clock, _offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(60), 0, clock);
    let key = SarKey::new(&identity("ada", &[]), "list", "snapshots", None, None);

    decisions.put(key.clone(), true);
    assert_eq!(decisions.get(&key), None);
    assert_eq!(decisions.len(), 0);
}

/// The subtlety that separates this from an idle-expiring cache: reading a
/// decision must NOT extend its life. If it did, a continuously-active
/// session would hold a stale allow forever — precisely the caller for whom
/// a revoked RoleBinding matters most.
#[test]
fn reading_a_decision_does_not_extend_its_ttl() {
    let (clock, offset) = fake_clock();
    let decisions = Decisions::new(Duration::from_secs(60), 64, clock);
    let key = SarKey::new(&identity("ada", &[]), "list", "snapshots", None, None);
    decisions.put(key.clone(), true);

    // Read it repeatedly as the clock advances, the way a busy session would.
    for t in [10_000, 20_000, 30_000, 40_000, 50_000] {
        offset.store(t, Ordering::SeqCst);
        assert_eq!(decisions.get(&key), Some(true));
    }

    offset.store(60_000, Ordering::SeqCst);
    assert_eq!(
        decisions.get(&key),
        None,
        "the TTL runs from when the apiserver answered, not from the last read",
    );
}
