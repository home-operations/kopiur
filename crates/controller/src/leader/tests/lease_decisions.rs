use super::*;

#[test]
fn unheld_lease_is_claimed() {
    assert_eq!(decide(None, ME, secs(0), LEASE_DURATION), Decision::Claim);
}

#[test]
fn own_lease_is_renewed() {
    assert_eq!(
        decide(Some(ME), ME, secs(0), LEASE_DURATION),
        Decision::Renew
    );
    // Even one we somehow let go stale: still ours to re-stamp.
    assert_eq!(
        decide(Some(ME), ME, secs(9999), LEASE_DURATION),
        Decision::Renew
    );
}

#[test]
fn fresh_foreign_lease_means_standby() {
    assert_eq!(
        decide(Some(OTHER), ME, secs(1), LEASE_DURATION),
        Decision::Standby
    );
    // Boundary: unchanged for exactly lease-duration is NOT yet expired.
    assert_eq!(
        decide(Some(OTHER), ME, LEASE_DURATION, LEASE_DURATION),
        Decision::Standby
    );
}

#[test]
fn foreign_lease_unchanged_past_duration_is_claimed() {
    assert_eq!(
        decide(Some(OTHER), ME, LEASE_DURATION + secs(1), LEASE_DURATION),
        Decision::Claim
    );
}

#[test]
fn expiry_is_observation_based_not_wall_clock() {
    // The skew-immunity property in one line: a foreign lease we have only
    // JUST observed is honored no matter what its wall-clock renewTime
    // claims — decide() never even sees a wall-clock timestamp.
    assert_eq!(
        decide(Some(OTHER), ME, secs(0), LEASE_DURATION),
        Decision::Standby
    );
}

#[test]
fn renew_deadline_leaves_a_margin_before_lease_expiry() {
    // The no-split-brain invariant. The composed WORST CASE is the one that
    // matters and the one the old assertions missed: a leader can sleep a
    // full RENEW_PERIOD and then burn a full RENEW_DEADLINE window before
    // abdicating, so it is that SUM — not RENEW_DEADLINE alone — that has to
    // land inside LEASE_DURATION. At the old 5s RENEW_PERIOD the sum was
    // exactly 15s, i.e. zero margin against a standby's claim.
    let worst_case_abdication = RENEW_PERIOD + RENEW_DEADLINE;
    assert!(
        worst_case_abdication < LEASE_DURATION,
        "worst-case abdication {worst_case_abdication:?} must be < {LEASE_DURATION:?}"
    );
    // (also enforced at compile time by the const assertions on the
    // constants — this test states the reasoning the assertions encode.)
    assert!(RENEW_DEADLINE < LEASE_DURATION);
    assert!(RETRY_PERIOD < RENEW_DEADLINE);
    // A round must fit more than one attempt, or the window is decorative.
    assert!(
        RENEW_DEADLINE.as_secs_f64() / RETRY_PERIOD.as_secs_f64() >= 4.0,
        "the renew window must allow at least ~4 attempts"
    );
}

#[test]
fn observation_tracks_changes_and_staleness() {
    let mut obs = Observation::new();
    let view_a = (Some(OTHER.to_string()), None);
    let first = obs.track(view_a.clone());
    assert!(first < secs(1), "a fresh observation starts the clock");
    // Unchanged view: the clock keeps running (not reset).
    let second = obs.track(view_a);
    assert!(second >= first);
    // Changed view (renewTime moved): the clock resets.
    let view_b = (Some(OTHER.to_string()), Some(Timestamp::now()));
    let reset = obs.track(view_b);
    assert!(reset < secs(1), "an observed change resets the clock");
}
