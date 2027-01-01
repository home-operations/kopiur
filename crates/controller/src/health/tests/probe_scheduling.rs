use super::*;

#[test]
fn probe_due_truth_table() {
    let interval = std::time::Duration::from_secs(1800);
    // Disabled → never due.
    assert!(!health_probe_due(
        true,
        false,
        Some(&t(0).to_rfc3339()),
        interval,
        t(10_000)
    ));
    // Never bootstrapped → never due (a probe of a non-existent repo is meaningless).
    assert!(!health_probe_due(false, true, None, interval, t(10_000)));
    // Enabled + bootstrapped + never probed → due.
    assert!(health_probe_due(true, true, None, interval, t(10_000)));
    // Enabled + bootstrapped + interval not elapsed → not due.
    assert!(!health_probe_due(
        true,
        true,
        Some(&t(9_000).to_rfc3339()),
        interval,
        t(10_000)
    ));
    // Enabled + bootstrapped + interval elapsed → due.
    assert!(health_probe_due(
        true,
        true,
        Some(&t(0).to_rfc3339()),
        interval,
        t(10_000)
    ));
    // Crucially NOT keyed on phase==Ready: a repo that already raised an alert
    // (and stayed Ready) keeps probing — `bootstrapped_before` stays true.
}

// ---- #273: the launch-side attempt stamp -------------------------------

/// The attempt timeout used throughout these tests: the default Job deadline
/// (120s) plus the grace window (60s) = 180s.
fn attempt_timeout() -> std::time::Duration {
    probe_attempt_timeout(bootstrap_deadline_seconds(None))
}

#[test]
fn probe_action_truth_table() {
    let interval = std::time::Duration::from_secs(1800);
    let to = attempt_timeout();
    let action = |ready, boot, enabled, last: Option<&str>, attempt: Option<&str>, now| {
        probe_action(ready, boot, enabled, last, attempt, interval, to, now)
    };

    // Ready + enabled + bootstrapped + never probed + no attempt → launch.
    assert_eq!(
        action(true, true, true, None, None, t(10_000)),
        ProbeAction::Launch
    );
    // THE #273 ASSERTION: with a fresh attempt stamped, the pass must NOT launch
    // (i.e. must not recycle) — it must wait for that Job's result. On the buggy
    // code this state did not exist and the Job was recycled forever.
    assert_eq!(
        action(
            true,
            true,
            true,
            None,
            Some(&t(9_950).to_rfc3339()),
            t(10_000)
        ),
        ProbeAction::AwaitingResult
    );
    // The liveness escape: once the attempt is older than the timeout (a crashed
    // controller, a TTL-reaped Job, a result ConfigMap that never materialised),
    // the probe must become launchable again rather than wedging forever.
    assert_eq!(
        action(
            true,
            true,
            true,
            None,
            Some(&t(9_000).to_rfc3339()),
            t(10_000)
        ),
        ProbeAction::Launch
    );
    // Fail-open: an unparseable stamp must never wedge the probe.
    assert_eq!(
        action(true, true, true, None, Some("not-a-timestamp"), t(10_000)),
        ProbeAction::Launch
    );
    // Timer not elapsed → idle.
    assert_eq!(
        action(
            true,
            true,
            true,
            Some(&t(9_000).to_rfc3339()),
            None,
            t(10_000)
        ),
        ProbeAction::Idle
    );
    // Timer elapsed → launch again (the probe re-fires on cadence).
    assert_eq!(
        action(true, true, true, Some(&t(0).to_rfc3339()), None, t(10_000)),
        ProbeAction::Launch
    );
    // Disabled / never bootstrapped → idle regardless.
    assert_eq!(
        action(true, true, false, None, None, t(10_000)),
        ProbeAction::Idle
    );
    assert_eq!(
        action(true, false, true, None, None, t(10_000)),
        ProbeAction::Idle
    );
}

/// A repository that is NOT `Ready` must never produce probe activity, even when
/// every other input says a probe is due.
///
/// Two distinct hazards. (1) A probe must not race a real (re-)bootstrap: without
/// this guard a spec change opens a second livelock — the generation arm recycles
/// the fresh strict result before it can write `observedGeneration`. (2) A
/// terminally-`Failed` repository's lingering Job must not be re-read as a probe:
/// `finalize_probe_failure` writes `phase: Ready` under `onFailure: Alert` (or
/// below the failure threshold), so that would silently resurrect a failed
/// repository and open every downstream `repository_ready` gate.
#[test]
fn a_repository_that_is_not_ready_never_probes() {
    let interval = std::time::Duration::from_secs(1800);
    let to = attempt_timeout();
    // Due by every other measure, but not Ready.
    assert_eq!(
        probe_action(false, true, true, None, None, interval, to, t(10_000)),
        ProbeAction::Idle
    );
    // Even with a fresh attempt stamped, a non-Ready repo never claims the result.
    let upd = probe_action(
        false,
        true,
        true,
        None,
        Some(&t(9_950).to_rfc3339()),
        interval,
        to,
        t(10_000),
    );
    assert_eq!(upd, ProbeAction::Idle);
    assert!(
        !upd.awaits_result(),
        "a Failed/Initializing repository must never treat a finished Job as its \
             probe result — finalize_probe_failure would flip it back to Ready"
    );
}

/// #273 encoded as an executable regression: drive the pure predicates through the
/// real reconcile sequence and assert it CONVERGES.
///
/// On the buggy code the cycle was: due → recycle Job → recreate → completes →
/// still due (nothing ever stamped `lastProbeAt`, because the recycle returned
/// before `finalize_*`) → recycle → … forever. The launch-side stamp is what makes
/// the middle state (`AwaitingResult`) reachable, and therefore the timer clearable.
#[test]
fn probe_attempt_stamp_breaks_the_recycle_livelock() {
    let interval = std::time::Duration::from_secs(1800);
    let to = attempt_timeout();

    // Pass 1 — a Ready, bootstrapped repo with the probe on and nothing recorded.
    let mut last_probe_at: Option<String> = None;
    let mut probe_attempt_at: Option<String> = None;
    let first = probe_action(
        true,
        true,
        true,
        last_probe_at.as_deref(),
        probe_attempt_at.as_deref(),
        interval,
        to,
        t(10_000),
    );
    assert_eq!(first, ProbeAction::Launch);

    // The reconciler launches the Job and stamps the attempt (create-site write).
    probe_attempt_at = Some(t(10_000).to_rfc3339());

    // Pass 2 — the Job is running/finished. This MUST NOT be another Launch, or the
    // finished Job is recycled and we are back in the livelock.
    let second = probe_action(
        true,
        true,
        true,
        last_probe_at.as_deref(),
        probe_attempt_at.as_deref(),
        interval,
        to,
        t(10_020),
    );
    assert_eq!(
        second,
        ProbeAction::AwaitingResult,
        "#273: a launched probe must be awaited, not relaunched — relaunching \
             destroys the result that would stamp lastProbeAt"
    );
    assert!(
        second.awaits_result() && !second.launches(),
        "the finished Job must reach finalize_*, which is the only writer of \
             lastProbeAt"
    );

    // `finalize_*` runs: stamps lastProbeAt and CLEARS the attempt.
    last_probe_at = Some(t(10_020).to_rfc3339());
    probe_attempt_at = None;

    // Pass 3 — converged. Quiet until the interval elapses.
    assert_eq!(
        probe_action(
            true,
            true,
            true,
            last_probe_at.as_deref(),
            probe_attempt_at.as_deref(),
            interval,
            to,
            t(10_030),
        ),
        ProbeAction::Idle,
        "#273: the steady state after a completed probe must be quiet — a Launch \
             here means the bootstrap Job churns forever"
    );
    // ... and re-fires exactly once the interval has passed.
    assert_eq!(
        probe_action(
            true,
            true,
            true,
            last_probe_at.as_deref(),
            probe_attempt_at.as_deref(),
            interval,
            to,
            t(10_020 + 1800),
        ),
        ProbeAction::Launch,
        "the probe must still re-fire on cadence — fixing the loop must not mean \
             never probing again"
    );
}

/// A finished Job that no probe launched must never be claimed as a probe result.
/// This is what used to fabricate `lastHealthyAt` from a connect nobody requested.
#[test]
fn a_job_no_probe_launched_is_never_read_as_a_probe() {
    let interval = std::time::Duration::from_secs(1800);
    let to = attempt_timeout();
    // No attempt stamped (the Job came from a spec-change re-bootstrap or a
    // reverify) → the pass never claims its result.
    let action = probe_action(
        true,
        true,
        true,
        Some(&t(9_990).to_rfc3339()),
        None,
        interval,
        to,
        t(10_000),
    );
    assert!(!action.awaits_result());
}

#[test]
fn probe_attempt_timeout_outlives_the_job_deadline() {
    // The window must exceed the Job's own deadline, or an attempt is declared
    // abandoned while its Job is still legitimately running.
    let default = probe_attempt_timeout(bootstrap_deadline_seconds(None));
    assert!(
        default > std::time::Duration::from_secs(crate::consts::BOOTSTRAP_JOB_DEADLINE_SECS as u64),
        "the attempt window must outlive the Job deadline it waits on"
    );
    // A user raising activeDeadlineSeconds for a slow backend widens it too.
    assert!(probe_attempt_timeout(bootstrap_deadline_seconds(Some(900))) > default);
    assert_eq!(
        bootstrap_deadline_seconds(None),
        crate::consts::BOOTSTRAP_JOB_DEADLINE_SECS
    );
    assert_eq!(bootstrap_deadline_seconds(Some(42)), 42);
}

#[test]
fn probe_attempt_pending_truth_table() {
    let to = std::time::Duration::from_secs(180);
    assert!(!probe_attempt_pending(None, to, t(10_000)), "absent");
    assert!(
        !probe_attempt_pending(Some("garbage"), to, t(10_000)),
        "unparseable must fail OPEN so a bad value cannot wedge the probe"
    );
    assert!(probe_attempt_pending(
        Some(&t(9_950).to_rfc3339()),
        to,
        t(10_000)
    ));
    assert!(!probe_attempt_pending(
        Some(&t(9_000).to_rfc3339()),
        to,
        t(10_000)
    ));
}

#[test]
fn probe_attempt_health_patch_stamps_or_clears() {
    let now = t(200).to_rfc3339();
    assert_eq!(
        probe_attempt_health_patch(Some(&now))["probeAttemptAt"].as_str(),
        Some(now.as_str())
    );
    // A strict relaunch must CLEAR, and an empty object would not — the merge
    // patch needs an explicit null or the stale stamp survives.
    let cleared = probe_attempt_health_patch(None);
    assert!(
        cleared["probeAttemptAt"].is_null(),
        "must be an explicit null, got {cleared:?}"
    );
}

#[test]
fn probe_failure_health_patch_clears_the_attempt_stamp() {
    // The trap: `RepositoryHealthStatus` fields are `skip_serializing_if =
    // "Option::is_none"`, so serializing the typed struct directly ELIDES the
    // `None` and the launch stamp survives in the stored object — leaving the repo
    // stuck `AwaitingResult` and making the next finished Job read as a probe.
    let health = RepositoryHealthStatus {
        last_probe_at: Some(t(100).to_rfc3339()),
        last_healthy_at: Some(t(50).to_rfc3339()),
        consecutive_probe_failures: Some(2),
        first_failure_at: Some(t(80).to_rfc3339()),
        probe_attempt_at: Some(t(90).to_rfc3339()),
        last_failed_connect: None,
        last_early_connect_at: None,
    };
    let raw = serde_json::to_value(&health).unwrap();
    assert_eq!(
        raw["probeAttemptAt"].as_str(),
        Some(t(90).to_rfc3339().as_str()),
        "sanity: the typed struct round-trips the stamp"
    );

    let patch = probe_failure_health_patch(&health);
    assert!(
        patch["probeAttemptAt"].is_null(),
        "the failure patch must emit an explicit null to retire the attempt"
    );
    // ... while preserving everything the debounce depends on.
    assert_eq!(
        patch["lastProbeAt"].as_str(),
        Some(t(100).to_rfc3339().as_str())
    );
    assert_eq!(patch["consecutiveProbeFailures"].as_i64(), Some(2));
    assert_eq!(
        patch["firstFailureAt"].as_str(),
        Some(t(80).to_rfc3339().as_str())
    );
}
