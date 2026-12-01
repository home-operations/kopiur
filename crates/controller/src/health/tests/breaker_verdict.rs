use super::*;

// ---- #345 M4: the circuit breaker --------------------------------------

#[test]
fn breaker_verdict_truth_table() {
    use ProbeOnFailure::{Alert, Degrade};
    // Below the threshold: never open, either mode.
    assert_eq!(breaker_verdict(0, 3, Degrade), BreakerVerdict::StayReady);
    assert_eq!(breaker_verdict(2, 3, Degrade), BreakerVerdict::StayReady);
    assert_eq!(breaker_verdict(2, 3, Alert), BreakerVerdict::StayReady);
    // At the threshold: Degrade opens, Alert never does.
    assert_eq!(breaker_verdict(3, 3, Degrade), BreakerVerdict::Open);
    assert_eq!(breaker_verdict(3, 3, Alert), BreakerVerdict::StayReady);
    // Above the threshold: same split — Alert keeps the pre-#345 contract
    // no matter how long the outage runs.
    assert_eq!(breaker_verdict(50, 3, Degrade), BreakerVerdict::Open);
    assert_eq!(breaker_verdict(50, 3, Alert), BreakerVerdict::StayReady);
    // A non-positive threshold clamps to 1 (mirroring reconcile_probe_failure),
    // so a single failure opens under Degrade.
    assert_eq!(breaker_verdict(1, 0, Degrade), BreakerVerdict::Open);
    assert_eq!(breaker_verdict(0, 0, Degrade), BreakerVerdict::StayReady);
}

#[test]
fn both_probe_failure_kinds_open_the_breaker() {
    // `breaker_verdict` takes no kind on purpose: a backend that cannot be
    // confirmed healthy dooms backups whether it vanished, refuses
    // connections, or is merely too slow for the probe deadline. The
    // kind-mapped surfaces (reason/action/message) must still be distinct
    // and stable.
    assert_eq!(
        breaker_reason(ProbeFailureKind::Vanished),
        REPOSITORY_VANISHED_REASON
    );
    assert_eq!(
        breaker_reason(ProbeFailureKind::Unreachable),
        BACKEND_UNREACHABLE_REASON
    );
    assert_eq!(
        breaker_reason(ProbeFailureKind::TimedOut),
        PROBE_DEADLINE_EXCEEDED_REASON
    );
    assert_eq!(
        breaker_action(ProbeFailureKind::Vanished),
        VERIFY_BACKEND_ACTION
    );
    assert_eq!(
        breaker_action(ProbeFailureKind::Unreachable),
        CHECK_BACKEND_ACTION
    );
    assert_eq!(
        breaker_action(ProbeFailureKind::TimedOut),
        RAISE_BOOTSTRAP_DEADLINE_ACTION
    );
    for kind in [
        ProbeFailureKind::Vanished,
        ProbeFailureKind::Unreachable,
        ProbeFailureKind::TimedOut,
    ] {
        let msg = breaker_open_message(kind);
        assert!(msg.contains("paused until a connect succeeds"), "{msg}");
        assert!(msg.contains("retrying with backoff"), "{msg}");
    }
    // The two pre-#414 messages are pinned BYTE-IDENTICALLY: guarded no-op
    // status writes (and any operator tooling matching on them) depend on
    // the exact bytes not drifting when a new kind is added.
    assert_eq!(
        breaker_open_message(ProbeFailureKind::Vanished),
        "the backend is reachable but the kopia repository is missing. Backups, maintenance, \
             and replication are paused until a connect succeeds; retrying with backoff \
             (kopiur never auto-recreates)"
    );
    assert_eq!(
        breaker_open_message(ProbeFailureKind::Unreachable),
        "the repository backend is unreachable. Backups, maintenance, and replication are \
             paused until a connect succeeds; retrying with backoff"
    );
    // The vanished message must still refuse the destructive nudge.
    assert!(breaker_open_message(ProbeFailureKind::Vanished).contains("never auto-recreates"));
    // Only the TimedOut message says maintenance keeps running (#413): the
    // confirmed-down kinds really do pause maintenance, so their text must
    // NOT be softened.
    let timed_out = breaker_open_message(ProbeFailureKind::TimedOut);
    assert!(timed_out.contains("maintenance still runs"), "{timed_out}");
    assert!(
        !timed_out.contains("maintenance, and replication are paused"),
        "{timed_out}"
    );
    assert!(
        timed_out.contains("spec.bootstrap.failurePolicy.activeDeadlineSeconds"),
        "{timed_out}"
    );
    assert_eq!(ProbeFailureKind::Vanished.label(), "vanished");
    assert_eq!(ProbeFailureKind::Unreachable.label(), "unreachable");
    assert_eq!(ProbeFailureKind::TimedOut.label(), "timed_out");
}

#[test]
fn probe_failure_phase_maps_the_verdict_to_phase_and_requeue() {
    let steady = std::time::Duration::from_secs(300);
    // StayReady: the pre-#345 alert-only contract — phase Ready written
    // explicitly (a stray Degraded self-heals), steady probe cadence.
    let p = probe_failure_phase(
        BreakerVerdict::StayReady,
        ProbeFailureKind::Unreachable,
        steady,
    );
    assert!(!p.opened);
    assert_eq!(p.phase, RepositoryPhase::Ready);
    assert_eq!(p.phase_str, "Ready");
    assert_eq!(p.ready_reason, "Bootstrapped");
    assert!(p.ready_message.contains("backups"));
    assert_eq!(p.requeue, steady);
    // Open: Degraded + the byte-stable breaker message + a short hop into
    // the strict retry loop (which strict_retry_holdoff then governs).
    for kind in [
        ProbeFailureKind::Vanished,
        ProbeFailureKind::Unreachable,
        ProbeFailureKind::TimedOut,
    ] {
        let p = probe_failure_phase(BreakerVerdict::Open, kind, steady);
        assert!(p.opened);
        assert_eq!(p.phase, RepositoryPhase::Degraded);
        assert_eq!(p.phase_str, "Degraded");
        assert_eq!(p.ready_reason, breaker_reason(kind));
        assert_eq!(p.ready_message, breaker_open_message(kind));
        assert!(p.requeue < steady);
    }
}

#[test]
fn launch_phase_keeps_degraded_and_initializes_everything_else() {
    // Audit 3d: a Degraded repo's strict retry must not flap the phase to
    // Initializing every cycle (phase-keyed alerts/gauges would break).
    assert_eq!(launch_phase(Some(&RepositoryPhase::Degraded)), "Degraded");
    // Every other pre-Ready state keeps the pre-M4 Initializing.
    assert_eq!(launch_phase(None), "Initializing");
    assert_eq!(
        launch_phase(Some(&RepositoryPhase::Pending)),
        "Initializing"
    );
    assert_eq!(
        launch_phase(Some(&RepositoryPhase::Initializing)),
        "Initializing"
    );
    assert_eq!(launch_phase(Some(&RepositoryPhase::Ready)), "Initializing");
    assert_eq!(launch_phase(Some(&RepositoryPhase::Failed)), "Initializing");
    // Not a known-paused `Degraded` repository, so the launch reports plain
    // first-bootstrap progress rather than inventing a breaker state.
    assert_eq!(
        launch_phase(Some(&RepositoryPhase::Unknown("Upgrading".into()))),
        "Initializing"
    );
}

#[test]
fn strict_retry_backoff_doubles_from_120s_and_caps_at_the_shared_cap() {
    let secs = |n: i64| strict_retry_backoff(n).as_secs();
    assert_eq!(secs(0), 120);
    assert_eq!(secs(1), 240);
    assert_eq!(secs(2), 480);
    assert_eq!(secs(3), 960);
    // #415: the cap is the shared const (1800s = ~2 attempts/hour against
    // a paid-per-request store), so the curve and any consumer deriving
    // budgets from it can never disagree.
    assert_eq!(secs(4), STRICT_RETRY_BACKOFF_CAP_SECS);
    assert_eq!(secs(5), STRICT_RETRY_BACKOFF_CAP_SECS);
    assert_eq!(
        secs(1_000_000),
        STRICT_RETRY_BACKOFF_CAP_SECS,
        "huge streaks must not overflow"
    );
    assert_eq!(secs(-1), 120, "negative input is the base");
    assert_eq!(secs(i64::MIN), 120);
}

#[test]
fn strict_retry_holdoff_gates_the_relaunch_and_fails_open() {
    let stamp = t(10_000).to_rfc3339();
    // Degraded + streak 1 + fresh failure → hold for the remaining base 120s.
    let held = strict_retry_holdoff(true, 1, Some(&stamp), t(10_030))
        .expect("a fresh failure must hold the relaunch");
    assert_eq!(held.as_secs(), 90);
    // Streak 3 → backoff(2) = 480s from the last failure.
    let held = strict_retry_holdoff(true, 3, Some(&stamp), t(10_030)).unwrap();
    assert_eq!(held.as_secs(), 450);
    // Elapsed → launch now.
    assert!(strict_retry_holdoff(true, 1, Some(&stamp), t(10_200)).is_none());
    // Fail OPEN on every edge: not Degraded, no streak, absent/garbage stamp.
    assert!(strict_retry_holdoff(false, 5, Some(&stamp), t(10_030)).is_none());
    assert!(strict_retry_holdoff(true, 0, Some(&stamp), t(10_030)).is_none());
    assert!(strict_retry_holdoff(true, -2, Some(&stamp), t(10_030)).is_none());
    assert!(strict_retry_holdoff(true, 5, None, t(10_030)).is_none());
    assert!(strict_retry_holdoff(true, 5, Some("garbage"), t(10_030)).is_none());
}
