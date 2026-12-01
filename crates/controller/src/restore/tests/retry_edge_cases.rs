use super::*;

// --- review fixes on the #813 retry ------------------------------------------

/// A populator's phase is the aggregate of its claims, and it reads `Pending`
/// whenever every unsettled claim is only waiting, which now includes waiting
/// to retry. Holding such a populator at the Restore level stopped the fan-out:
/// a NEW claim got no record at all, which is the exact case in #813 one step
/// later (a sibling already caught by the outage).
#[test]
fn a_populator_with_claim_records_is_never_held_as_a_whole() {
    let status =
        |v: serde_json::Value| -> kopiur_api::RestoreStatus { serde_json::from_value(v).unwrap() };
    let waiting = status(serde_json::json!({
        "phase": "Pending",
        "claims": {
            "filled": { "phase": "Populated" },
            "caught": { "phase": "Pending", "reason": "AwaitingRepositoryRetry", "retry": { "attempts": 1 } }
        }
    }));
    // The populator: its claims decide, one by one.
    assert!(!gate_awaits_launch(Some(&waiting), true));
    // A populator nothing has claimed yet, or with no status: the Restore-level
    // gate still applies, exactly as before.
    assert!(gate_awaits_launch(
        Some(&status(serde_json::json!({ "phase": "Pending" }))),
        true
    ));
    assert!(gate_awaits_launch(None, true));
    // A direct restore is unaffected by any of this.
    assert!(gate_awaits_launch(
        Some(&status(serde_json::json!({ "phase": "Pending" }))),
        false
    ));
    assert!(!gate_awaits_launch(
        Some(&status(serde_json::json!({ "phase": "Restoring" }))),
        false
    ));
    // A launched populator that is mid-flight was already past the gate.
    assert!(!gate_awaits_launch(
        Some(&status(serde_json::json!({
            "phase": "Restoring", "claims": { "a": { "phase": "Populating" } }
        }))),
        true
    ));
}

/// The prime of a retry that must start clean is deleted AFTER the status
/// patch, and that delete can fail to land. The record says so (a retry with
/// no prime), and the next attempt waits on it instead of reusing the old one.
#[test]
fn a_retry_that_dropped_its_prime_makes_the_next_attempt_wait_for_the_delete() {
    let record = |prime: Option<&str>, retry: bool| kopiur_api::RestoreClaimStatus {
        phase: Some(RestoreClaimPhase::Pending),
        pvc_prime: prime.map(str::to_string),
        retry: retry.then(|| kopiur_api::RestoreRetryStatus {
            attempts: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(prime_recreate_pending(Some(&record(None, true))));
    // The ordinary retry keeps its prime: nothing to wait for.
    assert!(!prime_recreate_pending(Some(&record(
        Some("prime-u"),
        true
    ))));
    // A brand-new claim has no prime yet and no retry: not this case.
    assert!(!prime_recreate_pending(Some(&record(None, false))));
    assert!(!prime_recreate_pending(None));
}

#[test]
fn a_waiting_claim_keeps_the_message_it_already_has() {
    let retry = kopiur_api::RestoreRetryStatus {
        attempts: 1,
        next_attempt_at: Some("2026-12-01T00:00:30+00:00".into()),
        ..Default::default()
    };
    let first = repository_retry_message("populator: claiming PVC `data`", &retry, Some("nas"));
    let waiting = kopiur_api::RestoreClaimStatus {
        reason: Some("AwaitingRepositoryRetry".into()),
        message: Some(first.clone()),
        ..Default::default()
    };
    // A later pass that does not know the repository's name (it is derived
    // from the source, not named in spec) must not reword the message.
    assert_eq!(
        carried_retry_message(
            Some(&waiting),
            "populator: claiming PVC `data`",
            &retry,
            None
        ),
        first
    );
    // A record that was re-worded by something else (the repository hold) gets
    // the retry message back once it is waiting on the backoff again.
    let held = kopiur_api::RestoreClaimStatus {
        reason: Some("RepositoryNotReady".into()),
        message: Some("waiting for repository".into()),
        ..Default::default()
    };
    assert!(
        carried_retry_message(Some(&held), "populator: claiming PVC `data`", &retry, None)
            .contains("attempt 1 failed")
    );
}

#[test]
fn refusing_to_overwrite_directories_or_symlinks_also_makes_a_rerun_unsafe() {
    for key in ["overwriteDirectories", "overwriteSymlinks"] {
        let opts: kopiur_api::restore::RestoreOptions =
            serde_json::from_value(serde_json::json!({ key: false })).unwrap();
        assert!(!rerun_overwrites(Some(&opts)), "{key}");
    }
}

/// Greptile P1 on #815: `within` was checked only when a mover failed. A
/// restore that failed once with `within: 6h` and then waited out a day-long
/// outage would still launch, and write, when the repository returned. The
/// budget is now checked before every attempt and while waiting for one.
#[test]
fn the_retry_budget_is_checked_before_an_attempt_not_only_after_a_failure() {
    let retry = |attempts: u32| kopiur_api::RestoreRetryStatus {
        attempts,
        first_failed_at: Some("2026-12-01T00:00:00Z".into()),
        next_attempt_at: Some("2026-12-01T00:00:30Z".into()),
        ..Default::default()
    };
    let six_hours = retry_limits(None, Some(6 * 3600));
    // Waiting inside the window: carry on.
    assert!(!retry_budget_spent(
        Some(&retry(1)),
        six_hours,
        at("2026-12-01T05:59:00Z")
    ));
    // A day later, still on attempt 1: stop, never launch.
    assert!(retry_budget_spent(
        Some(&retry(1)),
        six_hours,
        at("2026-12-02T00:00:00Z")
    ));
    // maxAttempts lowered (or reached) while waiting.
    assert!(retry_budget_spent(
        Some(&retry(3)),
        retry_limits(Some(3), None),
        at("2026-12-01T00:01:00Z")
    ));
    assert!(!retry_budget_spent(
        Some(&retry(2)),
        retry_limits(Some(3), None),
        at("2026-12-01T00:01:00Z")
    ));
    // Retries turned off while waiting.
    assert!(retry_budget_spent(
        Some(&retry(1)),
        kopiur_api::RepositoryOutagePolicy::Fail,
        at("2026-12-01T00:01:00Z")
    ));
    // The default has no limit at all.
    assert!(!retry_budget_spent(
        Some(&retry(500)),
        retry_limits(None, None),
        at("2027-06-01T00:00:00Z")
    ));
    // The `attempts: 0` record written at launch, or no record, never stops anything.
    assert!(!retry_budget_spent(
        Some(&retry(0)),
        kopiur_api::RepositoryOutagePolicy::Fail,
        at("2027-01-01T00:00:00Z")
    ));
    assert!(!retry_budget_spent(
        None,
        six_hours,
        at("2027-01-01T00:00:00Z")
    ));
}
