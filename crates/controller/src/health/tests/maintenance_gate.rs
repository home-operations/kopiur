use super::*;

/// #413 maintenance deadlock: Degraded-because-slow must not withhold the
/// cure. The full gate truth table — phase × bootstrapped-before ×
/// `BackendReachable` shape. The deny-list is exactly
/// {BackendUnreachable, RepositoryVanished}: every other reason (a
/// deadline-killed probe, a future reason this build has never seen)
/// passes through as "maintenance may proceed" by construction.
#[test]
fn maintenance_gate_truth_table() {
    let br_false = |reason: &str| vec![reachable_cond("False", reason)];
    let br_true = || vec![reachable_cond("True", BACKEND_REACHABLE_REASON)];
    let uid = Some("uid-1");

    // Ready proceeds regardless of uniqueId or conditions.
    assert!(maintenance_may_proceed(
        Some(&RepositoryPhase::Ready),
        None,
        &[]
    ));
    assert!(maintenance_may_proceed(
        Some(&RepositoryPhase::Ready),
        uid,
        &br_false(BACKEND_UNREACHABLE_REASON)
    ));

    // Degraded + bootstrapped: proceeds unless confirmed down.
    let degraded = Some(&RepositoryPhase::Degraded);
    assert!(maintenance_may_proceed(degraded, uid, &[]));
    assert!(maintenance_may_proceed(degraded, uid, &br_true()));
    // The deadline-kill degradation (#414's reason) is NOT confirmation of
    // an outage — maintenance runs; so does any future unlisted reason.
    assert!(maintenance_may_proceed(
        degraded,
        uid,
        &br_false(PROBE_DEADLINE_EXCEEDED_REASON)
    ));
    assert!(maintenance_may_proceed(
        degraded,
        uid,
        &br_false("SomeFutureReason")
    ));
    // Confirmed unreachable / vanished: deferred (#345 breaker semantics).
    assert!(!maintenance_may_proceed(
        degraded,
        uid,
        &br_false(BACKEND_UNREACHABLE_REASON)
    ));
    assert!(!maintenance_may_proceed(
        degraded,
        uid,
        &br_false(REPOSITORY_VANISHED_REASON)
    ));
    // Degraded but never bootstrapped: nothing to maintain, deferred.
    assert!(!maintenance_may_proceed(degraded, None, &[]));

    // Every other phase defers, bootstrapped or not.
    for phase in [
        None,
        Some(&RepositoryPhase::Pending),
        Some(&RepositoryPhase::Initializing),
        Some(&RepositoryPhase::Failed),
    ] {
        assert!(
            !maintenance_may_proceed(phase, uid, &[]),
            "phase {phase:?} must defer"
        );
        assert!(!maintenance_may_proceed(phase, None, &[]));
    }
    let upgrading = RepositoryPhase::Unknown("Upgrading".into());
    assert!(
        !maintenance_may_proceed(Some(&upgrading), uid, &[]),
        "an unknown (newer-controller) phase must hold, not proceed"
    );
}
