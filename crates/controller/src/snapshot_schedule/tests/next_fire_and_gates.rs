use super::*;

#[test]
fn next_fire_is_deterministic_for_same_seed_and_after() {
    // 02:00 daily, no jitter. From 2026-05-24T03:00 the next slot is the
    // following day's 02:00.
    let after = at(2026, 5, 24, 3, 0);
    let a = next_fire("0 2 * * *", None, "uid-1", after, Tz::UTC).unwrap();
    let b = next_fire("0 2 * * *", None, "uid-1", after, Tz::UTC).unwrap();
    assert_eq!(a, b);
    assert_eq!(a, at(2026, 5, 25, 2, 0));
}

#[test]
fn next_fire_applies_deterministic_jitter_within_window() {
    let after = at(2026, 5, 24, 3, 0);
    let window = StdDuration::from_secs(1800); // 30m
    let fired = next_fire("0 2 * * *", Some(window), "uid-1", after, Tz::UTC).unwrap();
    let base = at(2026, 5, 25, 2, 0);
    let delta = (fired - base).num_seconds();
    assert!(
        (0..1800).contains(&delta),
        "jittered fire {fired} must be within [base, base+30m); delta={delta}"
    );
    // Deterministic: same inputs reproduce the exact same fire time.
    let again = next_fire("0 2 * * *", Some(window), "uid-1", after, Tz::UTC).unwrap();
    assert_eq!(fired, again);
}

#[test]
fn next_fire_resolves_jenkins_h() {
    // `H 2 * * *` must parse (H resolved deterministically) and land at
    // some minute past 02:00.
    let after = at(2026, 5, 24, 3, 0);
    let fired = next_fire("H 2 * * *", None, "uid-x", after, Tz::UTC).unwrap();
    assert_eq!(fired.format("%H").to_string(), "02");
}

#[test]
fn next_fire_rejects_bad_cron() {
    let after = at(2026, 5, 24, 3, 0);
    let err = next_fire("totally bad", None, "uid", after, Tz::UTC).unwrap_err();
    assert!(matches!(err, Error::InvalidSchedule(_)));
}

#[test]
fn next_fire_evaluates_cron_in_the_given_timezone() {
    // `0 2 * * *` is "2am wall-clock". In America/Chicago during CDT (UTC-5,
    // summer) the next 2am after 2026-05-24T03:00Z (= 2026-05-23 22:00 CDT) is
    // 2026-05-24 02:00 CDT = 2026-05-24T07:00Z. UTC would have given 05-25 02:00Z.
    let after = at(2026, 5, 24, 3, 0);
    let chicago = next_fire("0 2 * * *", None, "uid-1", after, Tz::America__Chicago).unwrap();
    assert_eq!(chicago, at(2026, 5, 24, 7, 0));
    let utc = next_fire("0 2 * * *", None, "uid-1", after, Tz::UTC).unwrap();
    assert_eq!(utc, at(2026, 5, 25, 2, 0));
    assert_ne!(chicago, utc);
}

#[test]
fn next_fire_is_dst_correct_across_the_spring_forward() {
    // US DST 2026 begins 2026-03-08 (clocks jump 02:00→03:00, CST→CDT). A 2am
    // daily cron after 2026-03-07T12:00Z must land on a real instant: the
    // 03-08 02:00 CST slot (= 08:00Z), not a skipped wall-clock time.
    let after = at(2026, 3, 7, 12, 0);
    let fired = next_fire("0 2 * * *", None, "uid-dst", after, Tz::America__Chicago).unwrap();
    assert_eq!(fired, at(2026, 3, 8, 8, 0));
}

#[test]
fn run_on_create_fires_once_then_is_idempotent() {
    // runOnCreate set, not suspended, no prior run -> fire on create.
    let mut spec = schedule_spec("0 2 * * *", false, ConcurrencyPolicy::Allow, None);
    spec.run_on_create = true;
    assert!(should_run_on_create(&spec, false));
    // Once a run is recorded (status.lastSchedule present), never re-fire.
    assert!(!should_run_on_create(&spec, true));
}

#[test]
fn run_on_create_defaults_off_and_respects_suspend() {
    // Default (runOnCreate unset) never fires on create.
    let off = schedule_spec("0 2 * * *", false, ConcurrencyPolicy::Allow, None);
    assert!(!should_run_on_create(&off, false));
    // Suspended schedules do not fire on create even with runOnCreate set.
    let mut suspended = schedule_spec("0 2 * * *", true, ConcurrencyPolicy::Allow, None);
    suspended.run_on_create = true;
    assert!(!should_run_on_create(&suspended, false));
}

#[test]
fn suspend_blocks_creation() {
    let spec = schedule_spec("0 2 * * *", true, ConcurrencyPolicy::Allow, None);
    let slot = at(2026, 5, 24, 2, 0);
    let now = at(2026, 5, 24, 2, 1);
    assert!(!should_create_backup(&spec, slot, now, false));
}

#[test]
fn forbid_skips_when_a_run_is_active() {
    let spec = schedule_spec("0 2 * * *", false, ConcurrencyPolicy::Forbid, None);
    let slot = at(2026, 5, 24, 2, 0);
    let now = at(2026, 5, 24, 2, 1);
    // Active run + Forbid → skip.
    assert!(!should_create_backup(&spec, slot, now, true));
    // No active run → proceed.
    assert!(should_create_backup(&spec, slot, now, false));
}

#[test]
fn allow_and_replace_proceed_even_when_active() {
    for p in [ConcurrencyPolicy::Allow, ConcurrencyPolicy::Replace] {
        assert!(concurrency_allows(p, true));
    }
    assert!(!concurrency_allows(ConcurrencyPolicy::Forbid, true));
}

#[test]
fn slot_not_due_yet_does_not_fire() {
    let spec = schedule_spec("0 2 * * *", false, ConcurrencyPolicy::Allow, None);
    let slot = at(2026, 5, 24, 2, 0);
    let now = at(2026, 5, 24, 1, 30); // before the slot
    assert!(!should_create_backup(&spec, slot, now, false));
}

#[test]
fn missed_starting_deadline_skips() {
    let spec = schedule_spec("0 2 * * *", false, ConcurrencyPolicy::Allow, Some(600));
    let slot = at(2026, 5, 24, 2, 0);
    // 20 minutes late, deadline is 10 minutes → missed.
    let now = at(2026, 5, 24, 2, 20);
    assert!(missed_deadline(slot, now, Some(600)));
    assert!(!should_create_backup(&spec, slot, now, false));
    // Within deadline → fires.
    let now_ok = at(2026, 5, 24, 2, 5);
    assert!(should_create_backup(&spec, slot, now_ok, false));
}
