use super::*;

/// The full breaker episode, driven through the pure fns in the order the
/// reconcilers compose them (the `probe_attempt_stamp_breaks_the_recycle_livelock`
/// style): Ready → probe failures to the threshold → the verdict opens →
/// the phase patch is `Degraded` → strict retry failures keep the phase
/// stable and grow the streak → a strict success heals everything.
#[test]
fn breaker_opens_on_threshold_holds_through_retries_and_heals_on_success() {
    let threshold = 3;
    let on_failure = ProbeOnFailure::Degrade;

    // Probe failures 1 and 2: streak grows, verdict stays Ready — the
    // finalize writes phase: Ready exactly as before (alert debounce).
    let now = t(100).to_rfc3339();
    let u1 = reconcile_probe_failure(
        &[],
        None,
        ProbeFailureKind::Unreachable,
        threshold,
        &now,
        Some(1),
    );
    assert_eq!(u1.health.consecutive_probe_failures, Some(1));
    assert_eq!(
        breaker_verdict(1, threshold, on_failure),
        BreakerVerdict::StayReady,
        "below the threshold the phase patch must stay Ready"
    );
    let u2 = reconcile_probe_failure(
        &[],
        Some(&u1.health),
        ProbeFailureKind::Unreachable,
        threshold,
        &now,
        Some(1),
    );
    assert_eq!(
        breaker_verdict(2, threshold, on_failure),
        BreakerVerdict::StayReady
    );

    // Probe failure 3: the threshold crossing. The loud condition + event
    // fire AND the verdict opens — the finalize patches phase: Degraded
    // with the stable breaker message on the Ready condition.
    let u3 = reconcile_probe_failure(
        &[],
        Some(&u2.health),
        ProbeFailureKind::Unreachable,
        threshold,
        &now,
        Some(1),
    );
    assert_eq!(u3.health.consecutive_probe_failures, Some(3));
    assert!(u3.event.is_some(), "the alert fires at the crossing");
    assert_eq!(
        breaker_verdict(3, threshold, on_failure),
        BreakerVerdict::Open
    );
    let open_conditions = crate::io::set_ready(
        &u3.conditions,
        Some(1),
        crate::io::ready_outcome_for_phase(&RepositoryPhase::Degraded),
        breaker_reason(ProbeFailureKind::Unreachable),
        breaker_open_message(ProbeFailureKind::Unreachable),
    );
    let ready = open_conditions
        .iter()
        .find(|c| c.type_ == crate::consts::READY_CONDITION)
        .unwrap();
    assert_eq!(ready.status, "False");
    assert_eq!(ready.reason, BACKEND_UNREACHABLE_REASON);
    assert!(ready.message.contains("paused until a connect succeeds"));
    let reconciling = open_conditions
        .iter()
        .find(|c| c.type_ == crate::consts::RECONCILING_CONDITION)
        .unwrap();
    assert_eq!(
        reconciling.status, "True",
        "Degraded is kstatus-Reconciling (self-healing), never Stalled"
    );
    // The failure patch clears the attempt stamp and pins the streak.
    let patch = probe_failure_health_patch(&u3.health);
    assert_eq!(patch["consecutiveProbeFailures"].as_i64(), Some(3));
    assert!(patch["probeAttemptAt"].is_null());

    // While open: the strict retry launch keeps the phase Degraded (no
    // Initializing flap) and is rate-limited by the holdoff...
    assert_eq!(launch_phase(Some(&RepositoryPhase::Degraded)), "Degraded");
    let last_failure = u3.health.last_probe_at.clone().unwrap();
    assert!(
        strict_retry_holdoff(true, 3, Some(&last_failure), t(110)).is_some(),
        "a fresh failure holds the relaunch for the backoff window"
    );
    // ... and a failed strict retry folds through the SAME sensor: the
    // streak keeps climbing (the outage-duration counter) with no repeat
    // event (same reason, already over threshold).
    let retry_now = t(700).to_rfc3339();
    let u4 = reconcile_probe_failure(
        &u3.conditions,
        Some(&u3.health),
        ProbeFailureKind::Unreachable,
        threshold,
        &retry_now,
        Some(1),
    );
    assert_eq!(u4.health.consecutive_probe_failures, Some(4));
    assert!(u4.event.is_none(), "no event spam while steadily failing");
    assert_eq!(
        breaker_verdict(4, threshold, on_failure),
        BreakerVerdict::Open,
        "the breaker stays open while the streak persists"
    );

    // Strict success: the unified success fold heals — streak cleared,
    // BackendReachable=True — which is what closes the breaker (the
    // success arm writes phase: Ready alongside this fold).
    let heal_now = t(1_300).to_rfc3339();
    let fold = success_fold(false, Some(&u4.health), false, &heal_now)
        .expect("a recorded streak must heal on any successful strict connect");
    assert_eq!(fold.reason, SuccessFoldReason::Heal);
    assert!(fold.health_patch["consecutiveProbeFailures"].is_null());
    assert!(fold.health_patch["firstFailureAt"].is_null());
    let healed = reconcile_probe_success(&u4.conditions, &heal_now, Some(1));
    let c = healed
        .conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .unwrap();
    assert_eq!(c.status, "True");
    // After healing, the sensor state folds nothing more (byte-stable
    // steady state) — the episode is over.
    let after = RepositoryHealthStatus {
        last_probe_at: Some(heal_now.clone()),
        last_healthy_at: Some(heal_now.clone()),
        consecutive_probe_failures: None,
        first_failure_at: None,
        probe_attempt_at: None,
        last_failed_connect: None,
        last_early_connect_at: None,
    };
    assert!(success_fold(false, Some(&after), true, &t(1_400).to_rfc3339()).is_none());
}

/// `onFailure: Alert` preserves the OLD contract end-to-end: any streak,
/// however long, yields `StayReady` — the finalize keeps writing
/// `phase: Ready` and only the condition/event/metric fire.
#[test]
fn alert_mode_never_opens_the_breaker() {
    for streak in [1, 3, 10, 1_000] {
        assert_eq!(
            breaker_verdict(streak, 3, ProbeOnFailure::Alert),
            BreakerVerdict::StayReady,
            "streak {streak} must stay Ready under Alert"
        );
    }
}

/// #415 relaunch metronome, encoded as an executable regression. The
/// result-less recycle route used to write NO `status.health`: the
/// holdoff's `lastProbeAt` anchor went stale, `elapsed` exceeded any
/// backoff window, and the gate failed open into a fresh cold-cache
/// connect every ~2.5 minutes, forever (24 billed attempts/hour against
/// B2). With the route folding `failure_streak_health` per failure, the
/// holdoff re-arms each cycle and the cadence decays
/// 120→240→480→960→1800s.
#[test]
fn recycled_bootstrap_failures_rearm_the_holdoff() {
    // The BUG, as the contrast case: streak recorded once (by the original
    // probe failures), never re-stamped by the recycle route. Once the
    // stale anchor's backoff window has elapsed, every subsequent pass
    // launches immediately — the metronome.
    let stale_anchor = t(0).to_rfc3339();
    for pass in 1..5 {
        let now = t(600 + pass * 150); // any time past the stale window
        assert!(
            strict_retry_holdoff(true, 3, Some(&stale_anchor), now).is_none(),
            "pass {pass}: a never-re-stamped anchor fails open — the pre-fix bug"
        );
    }

    // The FIX: each failed relaunch folds the streak++ and a fresh anchor,
    // so the gate holds for the full (growing) backoff after every failure.
    let mut health: Option<RepositoryHealthStatus> = None;
    let mut clock = 0i64;
    for (failure_n, expected_hold) in [(1, 120u64), (2, 240), (3, 480), (4, 960), (5, 1800)] {
        let now = t(clock).to_rfc3339();
        let folded = failure_streak_health(health.as_ref(), &now);
        assert_eq!(folded.consecutive_probe_failures, Some(failure_n));
        // Immediately after the failure the relaunch is gated for the full
        // backoff window…
        let held = strict_retry_holdoff(
            true,
            folded.consecutive_probe_failures.unwrap(),
            folded.last_probe_at.as_deref(),
            t(clock),
        )
        .unwrap_or_else(|| panic!("failure {failure_n} must re-arm the holdoff"));
        assert_eq!(
            held.as_secs(),
            expected_hold,
            "failure {failure_n} holds for the {expected_hold}s rung"
        );
        // …and releases once the window elapses (no wedge), which is when
        // the next attempt launches (and, here, fails again).
        assert!(
            strict_retry_holdoff(
                true,
                folded.consecutive_probe_failures.unwrap(),
                folded.last_probe_at.as_deref(),
                t(clock + expected_hold as i64),
            )
            .is_none(),
            "failure {failure_n}: the gate must release after {expected_hold}s"
        );
        clock += expected_hold as i64;
        health = Some(folded);
    }
}

/// The recycle route's fold IS the probe fold: `failure_streak_health`
/// must stay byte-equal to what `reconcile_probe_failure` records, across
/// prior-streak shapes, or the two writers drift apart.
#[test]
fn failure_streak_health_matches_the_probe_fold() {
    let now = t(500).to_rfc3339();
    for prior in [
        None,
        Some(health_with_failures(0)),
        Some(health_with_failures(3)),
        // A continuing streak with a missing firstFailureAt heals it.
        Some(RepositoryHealthStatus {
            last_probe_at: Some(t(100).to_rfc3339()),
            last_healthy_at: None,
            consecutive_probe_failures: Some(2),
            first_failure_at: None,
            probe_attempt_at: Some(t(90).to_rfc3339()),
            last_failed_connect: None,
            last_early_connect_at: None,
        }),
    ] {
        let folded = failure_streak_health(prior.as_ref(), &now);
        let probe = reconcile_probe_failure(
            &[],
            prior.as_ref(),
            ProbeFailureKind::Unreachable,
            3,
            &now,
            None,
        );
        assert_eq!(folded, probe.health, "prior {prior:?}");
    }
}

/// The recycle route's health patch must clear `probeAttemptAt` with an
/// explicit JSON null — every field is skip_serializing_if, so a direct
/// serialize can never clear it through a merge patch (the #273 class).
#[test]
fn recycle_route_health_patch_emits_the_explicit_null() {
    let folded = failure_streak_health(Some(&health_with_failures(1)), &t(100).to_rfc3339());
    let patch = probe_failure_health_patch(&folded);
    assert!(
        patch["probeAttemptAt"].is_null(),
        "must be an explicit null, got {patch:?}"
    );
    assert_eq!(patch["consecutiveProbeFailures"].as_i64(), Some(2));
    assert!(
        patch["lastProbeAt"].is_string(),
        "the holdoff anchor is stamped"
    );
    assert!(patch["firstFailureAt"].is_string());
}

/// The reset half of #415: after recycle-route failures, one successful
/// bootstrap folds Heal and nulls the streak/anchor, so the next episode
/// starts back at the 120s rung.
#[test]
fn success_clears_a_recycle_streak() {
    let now = t(1_000).to_rfc3339();
    let after_failures = failure_streak_health(
        Some(&failure_streak_health(None, &t(500).to_rfc3339())),
        &t(700).to_rfc3339(),
    );
    assert_eq!(after_failures.consecutive_probe_failures, Some(2));
    let fold = success_fold(false, Some(&after_failures), true, &now)
        .expect("a recorded streak must fold a Heal");
    let patch = fold.health_patch;
    assert!(patch["consecutiveProbeFailures"].is_null(), "{patch:?}");
    assert!(patch["firstFailureAt"].is_null(), "{patch:?}");
    assert!(patch["probeAttemptAt"].is_null(), "{patch:?}");
}
