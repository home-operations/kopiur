//! The readiness state machine over the cache's sync.

use super::*;

// --- the readiness state machine ---------------------------------------

#[test]
fn every_cache_health_maps_to_exactly_one_readiness_state() {
    assert_eq!(cache_state(CacheHealth::Syncing), CacheState::Syncing);
    assert_eq!(cache_state(CacheHealth::Synced), CacheState::Synced);
    assert_eq!(
        cache_state(CacheHealth::WatchEnded { kind: "Snapshot" }),
        CacheState::WatchEnded,
    );
}

/// A store set that synced before this task was spawned must be *seen*, not
/// waited past — `watch` delivers the current value, and a `changed()` that
/// skipped it would hang for the whole budget over a healthy cache.
#[tokio::test]
async fn an_already_synced_cache_is_recognised_without_waiting() {
    let (tx, mut rx) = watch::channel(CacheHealth::Synced);
    assert_eq!(initial_cache_state(&mut rx).await, CacheState::Synced);
    drop(tx);
}

#[tokio::test]
async fn a_sync_inside_the_budget_is_recognised() {
    let (tx, mut rx) = watch::channel(CacheHealth::Syncing);
    let publisher = tokio::spawn(async move {
        tokio::task::yield_now().await;
        let _ = tx.send(CacheHealth::Synced);
        tx
    });

    assert_eq!(initial_cache_state(&mut rx).await, CacheState::Synced);
    drop(publisher.await.expect("publisher"));
}

/// The budget branch. The clock is paused, so this costs no wall time and
/// still exercises the real `CACHE_SYNC_TIMEOUT`.
#[tokio::test(start_paused = true)]
async fn a_cache_that_never_syncs_times_out_rather_than_waiting_forever() {
    // The sender is held, so the channel stays open and only the budget can
    // end the wait.
    let (_tx, mut rx) = watch::channel(CacheHealth::Syncing);
    assert_eq!(initial_cache_state(&mut rx).await, CacheState::SyncTimedOut);
}

#[tokio::test]
async fn a_watch_that_ended_before_the_sync_is_terminal_not_a_timeout() {
    let (tx, mut rx) = watch::channel(CacheHealth::WatchEnded { kind: "Snapshot" });
    assert_eq!(initial_cache_state(&mut rx).await, CacheState::WatchEnded);
    drop(tx);
}

/// Every sender gone means `Syncing` can never become anything else, so the
/// honest answer is the terminal one rather than a wait that never ends.
#[tokio::test]
async fn a_closed_channel_ends_the_wait_instead_of_hanging() {
    let (tx, mut rx) = watch::channel(CacheHealth::Syncing);
    drop(tx);
    assert_eq!(settled(&mut rx).await, CacheState::WatchEnded);
}

/// The recovery path: a sync that lands after the budget must make the pod
/// ready without a restart. Nothing exercised this before.
#[tokio::test(start_paused = true)]
async fn readiness_recovers_when_a_slow_cache_syncs_after_the_budget() {
    let (tx, rx) = watch::channel(CacheHealth::Syncing);
    let readiness = Arc::new(Readiness::new(false));
    let tracker = tokio::spawn(track_cache_readiness(rx, Arc::clone(&readiness)));

    // Let the budget expire (paused clock: no wall time).
    tokio::time::sleep(CACHE_SYNC_TIMEOUT * 2).await;
    assert_eq!(readiness.cache(), CacheState::SyncTimedOut);
    assert_eq!(
        readiness.reasons(),
        ["impersonation-unavailable", "cache-sync-timed-out"]
    );

    tx.send(CacheHealth::Synced)
        .expect("the tracker is listening");
    tokio::task::yield_now().await;
    assert_eq!(readiness.cache(), CacheState::Synced);

    drop(tx);
    tracker.await.expect("the tracker must not panic");
}

/// The degrade path, end to end through the thing `/readyz` actually reads:
/// a reflector dying AFTER the cache went green must take readiness with it.
#[tokio::test]
async fn readiness_degrades_when_a_reflector_dies_after_the_sync() {
    let (tx, rx) = watch::channel(CacheHealth::Synced);
    let readiness = Arc::new(Readiness::new(false));
    readiness.impersonation_ok.store(true, Ordering::Relaxed);
    let tracker = tokio::spawn(track_cache_readiness(rx, Arc::clone(&readiness)));

    tokio::task::yield_now().await;
    assert!(
        readiness.reasons().is_empty(),
        "a synced cache with impersonation up is ready: {:?}",
        readiness.reasons(),
    );

    tx.send(CacheHealth::WatchEnded { kind: "Snapshot" })
        .expect("the tracker is listening");
    tokio::task::yield_now().await;

    assert_eq!(readiness.cache(), CacheState::WatchEnded);
    assert_eq!(
        readiness.reasons(),
        ["cache-watch-ended"],
        "/readyz must 503 rather than answer ok over a frozen store",
    );

    drop(tx);
    tracker.await.expect("the tracker must not panic");
}

/// The tracker outliving its channel is itself a reason to stop serving:
/// nothing is watching the cache any more.
#[tokio::test]
async fn a_lost_supervisor_leaves_the_pod_unready() {
    let (tx, rx) = watch::channel(CacheHealth::Synced);
    let readiness = Arc::new(Readiness::new(false));
    readiness.impersonation_ok.store(true, Ordering::Relaxed);
    let tracker = tokio::spawn(track_cache_readiness(rx, Arc::clone(&readiness)));

    tokio::task::yield_now().await;
    drop(tx);
    tracker.await.expect("the tracker must not panic");

    assert_eq!(readiness.cache(), CacheState::WatchEnded);
    assert_eq!(readiness.reasons(), ["cache-watch-ended"]);
}
