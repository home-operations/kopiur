use super::*;

#[test]
fn probe_failure_debounces_until_threshold_then_fires_once() {
    let now = t(100).to_rfc3339();
    // 1st failure (threshold 3): counter increments, NO loud condition, NO event.
    let u1 = reconcile_probe_failure(&[], None, ProbeFailureKind::Vanished, 3, &now, Some(1));
    assert_eq!(u1.health.consecutive_probe_failures, Some(1));
    assert!(u1.event.is_none(), "no alert before the threshold");
    assert!(
        u1.conditions
            .iter()
            .all(|c| c.type_ != BACKEND_REACHABLE_CONDITION),
        "no BackendReachable condition during debounce"
    );

    // 2nd failure: still below threshold.
    let u2 = reconcile_probe_failure(
        &[],
        Some(&health_with_failures(1)),
        ProbeFailureKind::Vanished,
        3,
        &now,
        Some(1),
    );
    assert_eq!(u2.health.consecutive_probe_failures, Some(2));
    assert!(u2.event.is_none());

    // 3rd failure: crosses threshold → loud condition + event fire ONCE.
    let u3 = reconcile_probe_failure(
        &[],
        Some(&health_with_failures(2)),
        ProbeFailureKind::Vanished,
        3,
        &now,
        Some(1),
    );
    assert_eq!(u3.health.consecutive_probe_failures, Some(3));
    let c = u3
        .conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .expect("BackendReachable condition raised at threshold");
    assert_eq!(c.status, "False");
    assert_eq!(c.reason, REPOSITORY_VANISHED_REASON);
    let ev = u3.event.expect("event on threshold crossing");
    assert_eq!(ev.reason, REPOSITORY_VANISHED_REASON);
    assert!(ev.message.contains("repository is missing"));
    assert!(
        ev.message
            .to_lowercase()
            .contains("data blobs may still remain")
    );

    // 4th failure: still over threshold, same reason → NO repeat event.
    let u4 = reconcile_probe_failure(
        &[reachable_cond("False", REPOSITORY_VANISHED_REASON)],
        Some(&health_with_failures(3)),
        ProbeFailureKind::Vanished,
        3,
        &now,
        Some(1),
    );
    assert_eq!(u4.health.consecutive_probe_failures, Some(4));
    assert!(u4.event.is_none(), "no repeat event while steadily failing");
}

#[test]
fn vanished_and_unreachable_are_distinct() {
    let now = t(100).to_rfc3339();
    let vanished = reconcile_probe_failure(
        &[],
        Some(&health_with_failures(0)),
        ProbeFailureKind::Vanished,
        1,
        &now,
        None,
    );
    assert_eq!(
        vanished
            .conditions
            .iter()
            .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
            .unwrap()
            .reason,
        REPOSITORY_VANISHED_REASON
    );
    let unreachable = reconcile_probe_failure(
        &[],
        Some(&health_with_failures(0)),
        ProbeFailureKind::Unreachable,
        1,
        &now,
        None,
    );
    let c = unreachable
        .conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .unwrap();
    assert_eq!(c.reason, BACKEND_UNREACHABLE_REASON);
    // The unreachable message must NOT claim a vanish (no destructive nudge).
    let ev = unreachable.event.unwrap();
    assert!(!ev.message.contains("repository is missing"));
    assert!(ev.message.contains("not treated as a wipe"));
    // #414: the third kind — a deadline-killed probe — carries its own
    // reason; it must claim neither a vanish nor an outage.
    let timed_out = reconcile_probe_failure(
        &[],
        Some(&health_with_failures(0)),
        ProbeFailureKind::TimedOut,
        1,
        &now,
        None,
    );
    let c = timed_out
        .conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .unwrap();
    assert_eq!(c.reason, PROBE_DEADLINE_EXCEEDED_REASON);
    assert_ne!(c.reason, BACKEND_UNREACHABLE_REASON);
    let ev = timed_out.event.unwrap();
    assert_eq!(ev.action, RAISE_BOOTSTRAP_DEADLINE_ACTION);
    assert!(
        !ev.message.contains("repository is missing"),
        "{}",
        ev.message
    );
    assert!(
        !ev.message.contains("credentials or the lock failed"),
        "{}",
        ev.message
    );
}

/// #414 message obligations for the deadline-kill probe alert: the what
/// (deadline kill + streak), the why (cold-cache connect scales with the
/// index), the not-an-outage disclaimer, and the fix (raise the deadline;
/// maintenance keeps running and shrinks connect time).
#[test]
fn deadline_kill_message_obligations() {
    let now = t(100).to_rfc3339();
    let upd = reconcile_probe_failure(
        &[],
        Some(&health_with_failures(2)),
        ProbeFailureKind::TimedOut,
        3,
        &now,
        None,
    );
    let msg = &upd.event.expect("threshold crossed → event").message;
    assert!(msg.contains("activeDeadlineSeconds"), "{msg}");
    assert!(
        msg.contains("3 consecutive deadline-killed probes"),
        "{msg}"
    );
    assert!(msg.contains("may be reachable but slow"), "{msg}");
    assert!(msg.contains("not an outage"), "{msg}");
    assert!(
        msg.contains("spec.bootstrap.failurePolicy.activeDeadlineSeconds"),
        "{msg}"
    );
    assert!(msg.contains("maintenance"), "{msg}");
    assert!(msg.contains("keeps running"), "{msg}");
}

#[test]
fn reason_change_over_threshold_re_fires_event() {
    let now = t(100).to_rfc3339();
    // Already over threshold as Unreachable; a probe now classifies Vanished
    // (an escalation) → the event must fire again so the alert isn't swallowed.
    let upd = reconcile_probe_failure(
        &[reachable_cond("False", BACKEND_UNREACHABLE_REASON)],
        Some(&health_with_failures(5)),
        ProbeFailureKind::Vanished,
        3,
        &now,
        None,
    );
    let ev = upd.event.expect("reason change re-fires the event");
    assert_eq!(ev.reason, REPOSITORY_VANISHED_REASON);
}

#[test]
fn probe_success_resets_debounce_and_clears_condition() {
    let now = t(200).to_rfc3339();
    let upd = reconcile_probe_success(
        &[reachable_cond("False", REPOSITORY_VANISHED_REASON)],
        &now,
        Some(2),
    );
    let c = upd
        .conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .unwrap();
    assert_eq!(c.status, "True");
    assert_eq!(c.reason, BACKEND_REACHABLE_REASON);
    assert_eq!(upd.health.consecutive_probe_failures, None, "streak reset");
    assert_eq!(upd.health.first_failure_at, None);
    assert_eq!(upd.health.last_healthy_at.as_deref(), Some(now.as_str()));
    assert!(upd.event.is_none());
}
