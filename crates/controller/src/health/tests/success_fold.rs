use super::*;

// ---- #345 M3: the unified success fold --------------------------------

/// A fully-seeded, healthy `status.health` — the steady state.
fn seeded_healthy() -> RepositoryHealthStatus {
    RepositoryHealthStatus {
        last_probe_at: Some(t(100).to_rfc3339()),
        last_healthy_at: Some(t(100).to_rfc3339()),
        consecutive_probe_failures: None,
        first_failure_at: None,
        probe_attempt_at: None,
        last_failed_connect: None,
        last_early_connect_at: None,
    }
}

#[test]
fn success_fold_truth_table() {
    let now = t(200).to_rfc3339();

    // Probe run → always folds (the probe deletes its Job, so once-only).
    let probe = success_fold(true, Some(&seeded_healthy()), true, &now).expect("probe folds");
    assert_eq!(probe.reason, SuccessFoldReason::Probe);

    // Strict + lastProbeAt None (fresh repo or pre-#345 upgrade) → seed, so
    // health_probe_due does not fire a redundant probe Job fleet-wide.
    let seed = success_fold(false, None, false, &now).expect("seeding folds");
    assert_eq!(seed.reason, SuccessFoldReason::Seed);
    let seed2 = success_fold(false, Some(&RepositoryHealthStatus::default()), false, &now)
        .expect("empty health seeds too");
    assert_eq!(seed2.reason, SuccessFoldReason::Seed);

    // Strict + a recorded failing streak → heal (clears the streak; this is
    // what closes the breaker on a successful re-connect in M4).
    let heal = success_fold(false, Some(&health_with_failures(2)), false, &now)
        .expect("a failing streak heals");
    assert_eq!(heal.reason, SuccessFoldReason::Heal);

    // Strict + firstFailureAt lingering (streak count already cleared) → heal.
    let lingering = RepositoryHealthStatus {
        first_failure_at: Some(t(80).to_rfc3339()),
        ..seeded_healthy()
    };
    assert_eq!(
        success_fold(false, Some(&lingering), true, &now)
            .expect("lingering firstFailureAt heals")
            .reason,
        SuccessFoldReason::Heal
    );

    // Strict + seeded + healthy counters but BackendReachable not True
    // (stale False, or the condition is absent) → heal the condition.
    assert_eq!(
        success_fold(false, Some(&seeded_healthy()), false, &now)
            .expect("a non-True BackendReachable heals")
            .reason,
        SuccessFoldReason::Heal
    );

    // THE no-op case: strict + seeded + healthy + condition True → None.
    // This is what keeps the lingering-Job re-read byte-stable (no hot loop).
    assert!(
        success_fold(false, Some(&seeded_healthy()), true, &now).is_none(),
        "the steady-state pass must contribute NOTHING to the status patch"
    );
}

#[test]
fn success_fold_converges_after_one_write() {
    // Apply a Seed write's effect (lastProbeAt stamped, condition True) and
    // assert the next lingering-Job re-read folds nothing — the whole point
    // of the conditional fold is that pass 2..N are byte-stable no-ops.
    let now = t(200).to_rfc3339();
    let fold = success_fold(false, None, false, &now).expect("pass 1 seeds");
    assert_eq!(fold.reason, SuccessFoldReason::Seed);
    let after = RepositoryHealthStatus {
        last_probe_at: Some(now.clone()),
        last_healthy_at: Some(now.clone()),
        consecutive_probe_failures: None,
        first_failure_at: None,
        probe_attempt_at: None,
        last_failed_connect: None,
        last_early_connect_at: None,
    };
    assert!(
        success_fold(false, Some(&after), true, &t(210).to_rfc3339()).is_none(),
        "pass 2 must be a no-op"
    );
}

#[test]
fn success_fold_patch_reuses_the_explicit_null_clears() {
    // The fold's patch must be probe_success_health_patch's shape: a heal
    // that omitted the RFC 7386 nulls would leave the failing streak in the
    // stored object and re-fire the loud alert on the next single failure.
    let now = t(200).to_rfc3339();
    let fold = success_fold(false, Some(&health_with_failures(3)), false, &now).unwrap();
    assert_eq!(fold.health_patch, probe_success_health_patch(&now));
    assert!(fold.health_patch["consecutiveProbeFailures"].is_null());
    assert!(fold.health_patch["firstFailureAt"].is_null());
    assert!(fold.health_patch["probeAttemptAt"].is_null());
}

#[test]
fn backend_reachable_true_reads_only_the_true_state() {
    assert!(!backend_reachable_true(&[]), "absent is not True");
    assert!(!backend_reachable_true(&[reachable_cond(
        "False",
        REPOSITORY_VANISHED_REASON
    )]));
    assert!(backend_reachable_true(&[reachable_cond(
        "True",
        BACKEND_REACHABLE_REASON
    )]));
    // Other condition types are ignored.
    assert!(!backend_reachable_true(&[cond("True")]));
}

#[test]
fn probe_success_health_patch_emits_explicit_nulls_to_clear_the_debounce() {
    // The patch MUST carry explicit JSON `null` for the two debounce fields:
    // status is written with a JSON merge-patch (RFC 7386), and an omitted key
    // leaves the prior failing streak in place — which would re-fire the loud
    // alert on the very next single failure, defeating `failureThreshold`.
    let now = t(200).to_rfc3339();
    let patch = probe_success_health_patch(&now);
    assert_eq!(patch["lastProbeAt"].as_str(), Some(now.as_str()));
    assert_eq!(patch["lastHealthyAt"].as_str(), Some(now.as_str()));
    assert!(
        patch["consecutiveProbeFailures"].is_null(),
        "must be explicit null so the merge clears it, got {:?}",
        patch["consecutiveProbeFailures"]
    );
    assert!(
        patch["firstFailureAt"].is_null(),
        "must be explicit null so the merge clears it, got {:?}",
        patch["firstFailureAt"]
    );
    // #273: the launch-side attempt stamp must be retired here too. If it survives,
    // the next pass still reads `AwaitingResult` and the probe never re-fires.
    assert!(
        patch["probeAttemptAt"].is_null(),
        "must be explicit null so the merge retires the attempt, got {:?}",
        patch["probeAttemptAt"]
    );
}
