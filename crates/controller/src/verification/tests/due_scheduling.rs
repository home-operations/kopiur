use super::*;

#[test]
fn first_ever_reconcile_is_due_and_prefers_deep() {
    // No lastVerified, but UNLOCKED (a successful backup exists) → both due; deep
    // wins (it subsumes quick). The catch-up semantics are preserved once unlocked.
    let v = verification(Some("*/5 * * * *"), Some("0 3 * * 0"));
    let (tier, _slot) = due_tier(&v, "seed", None, Utc::now(), None, true).expect("due");
    assert_eq!(tier, VerifyTierKind::Deep);
}

#[test]
fn quick_only_is_due_when_no_deep() {
    let v = verification(Some("*/5 * * * *"), None);
    let (tier, _) = due_tier(&v, "seed", None, Utc::now(), None, true).expect("due");
    assert_eq!(tier, VerifyTierKind::Quick);
}

// A fixed mid-slot instant (Saturday 12:02:33 UTC) for tests that anchor a
// last-run time relative to "now". With a live Utc::now(), a run landing in
// the first second after a cron boundary (e.g. 05:15:00 for `*/5 * * * *`)
// puts a genuinely new slot between the `now - 1s` anchor and now, and the
// kernel rightly fires — a ~1/300 CI flake, not an operator bug. Same
// pinning as `maintenance::tests::pinned_now`.
fn pinned_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-06T12:02:33Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn not_due_right_after_a_run() {
    let now = pinned_now();
    let just = now - chrono::Duration::seconds(1);
    let v = verification(Some("*/5 * * * *"), Some("0 3 * * 0"));
    assert!(
        due_tier(&v, "seed", Some(just), now, None, true).is_none(),
        "a tier that just ran must not be immediately due again"
    );
}

#[test]
fn no_schedules_is_never_due() {
    let v = verification(None, None);
    assert!(due_tier(&v, "seed", None, Utc::now(), None, true).is_none());
    assert!(due_tier(&v, "seed", None, Utc::now(), None, true).is_none());
}

#[test]
fn old_shape_quick_without_schedule_is_disabled_not_paniced() {
    // GitHub #174 decode-tolerance: a stale persisted `quick: {cron: ...}` object
    // decodes as `quick: Some(QuickVerification { schedule: None })`. The reconciler
    // must treat it as "quick tier disabled" — never due, no panic/wedge. (New
    // writes of this shape are blocked at admission.)
    let v = Verification {
        quick: Some(QuickVerification {
            schedule: None,
            ..Default::default()
        }),
        deep: None,
        success_expr: None,
        verify_files_percent: None,
    };
    assert!(
        due_tier(&v, "seed", None, Utc::now(), None, true).is_none(),
        "quick with no schedule must be disabled, not due"
    );
    // And it doesn't spin either: with no live schedule at all, the wakeup floors
    // at the steady cadence rather than the 30s past-due hot loop, so an unmigrated
    // quick-only policy doesn't re-reconcile every 30s forever.
    let wake = next_verify_wakeup(&v, "seed", None, Utc::now(), None);
    assert_eq!(wake, REQUEUE_GATED);
    // idle_requeue agrees when the policy is unlocked (a successful backup exists):
    // no live schedule => steady cadence, not the hot loop.
    let idle = idle_requeue(&v, "seed", None, Utc::now(), None, true);
    assert_eq!(idle, REQUEUE_GATED);
}

#[test]
fn gated_requeue_is_steady_not_the_30s_hot_loop() {
    // While gated, the past-due catch-up slot must NOT drive next_verify_wakeup's
    // 30s REQUEUE_RUNNING; idle_requeue returns the steady cadence instead.
    let now = Utc::now();
    let v = verification(Some("*/5 * * * *"), Some("0 3 * * 0"));
    let gated = idle_requeue(&v, "seed", None, now, None, false);
    assert_eq!(gated, REQUEUE_GATED);
    assert!(
        gated > REQUEUE_RUNNING,
        "gated requeue must not be the 30s hot loop"
    );
    // Unlocked with a past-due slot DOES want the prompt 30s cadence (the caller
    // then spawns/tracks the Job) — guards that the gate only affects the locked path.
    assert_eq!(
        idle_requeue(&v, "seed", None, now, None, true),
        REQUEUE_RUNNING,
        "an unlocked past-due policy keeps the prompt cadence"
    );
}

#[test]
fn wakeup_is_capped() {
    let now = Utc::now();
    let just = now - chrono::Duration::seconds(1);
    // Daily deep, ran moments ago → next ~24h out, but capped to the heartbeat.
    let v = verification(None, Some("0 3 * * *"));
    assert!(next_verify_wakeup(&v, "seed", Some(just), now, None) <= REQUEUE_CAP);
}

#[test]
fn due_tier_honors_repo_schedule_default_timezone() {
    // A cron pinned to a specific wall-clock hour is due/not-due depending on
    // which timezone it's evaluated in — proof the repo default actually
    // reaches the scheduling decision, not just the CronSpec's own field.
    let now = DateTime::parse_from_rfc3339("2026-06-09T05:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let last_verified = Some(now - chrono::Duration::hours(2));
    // 05:00 UTC has already passed; 05:00 America/Los_Angeles (UTC-7 in June)
    // is still ~6.5h out. No own timezone on the CronSpec — must come from
    // the repo default.
    let v = verification(Some("0 5 * * *"), None);
    assert!(
        due_tier(&v, "seed", last_verified, now, None, true).is_some(),
        "UTC (no repo default) → 05:00 UTC has already passed"
    );
    assert!(
        due_tier(
            &v,
            "seed",
            last_verified,
            now,
            Some(&tz_defaults("America/Los_Angeles")),
            true
        )
        .is_none(),
        "repo scheduleDefaults.timezone must shift the evaluated slot"
    );
}

#[test]
fn due_tier_own_timezone_wins_over_repo_default() {
    let now = DateTime::parse_from_rfc3339("2026-06-09T05:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let last_verified = Some(now - chrono::Duration::hours(2));
    let mut v = verification(Some("0 5 * * *"), None);
    v.quick
        .as_mut()
        .unwrap()
        .schedule
        .as_mut()
        .unwrap()
        .timezone = Some("UTC".into());
    // Own timezone (UTC) says the slot is due; the repo default
    // (America/Los_Angeles, which would push the slot hours into the future)
    // must be ignored.
    assert!(
        due_tier(
            &v,
            "seed",
            last_verified,
            now,
            Some(&tz_defaults("America/Los_Angeles")),
            true
        )
        .is_some(),
        "the CronSpec's own timezone must win over the repo default"
    );
}
