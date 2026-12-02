use super::*;

#[test]
fn refresh_due_gates_on_the_stamp() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    // Never scanned → due.
    assert!(refresh_due(None, interval, now));
    // Unparseable stamp → due (defensive).
    assert!(refresh_due(Some("not-a-time"), interval, now));
    // Fresh → not due.
    let fresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    assert!(!refresh_due(Some(&fresh), interval, now));
    // Stale → due.
    let stale = (now - chrono::Duration::minutes(61)).to_rfc3339();
    assert!(refresh_due(Some(&stale), interval, now));
}

#[test]
fn reverify_due_honors_once_and_only_while_ready() {
    // No request → never.
    assert!(!reverify_due(None, None, true));
    // Fresh request, Ready, never honored → force the re-probe.
    assert!(reverify_due(Some("t1"), None, true));
    // Already honored this exact token → no-op (the loop guard).
    assert!(!reverify_due(Some("t1"), Some("t1"), true));
    // A genuinely newer token re-fires.
    assert!(reverify_due(Some("t2"), Some("t1"), true));
    // Not Ready (already re-probing / Failed) → never force; the gate holds.
    assert!(!reverify_due(Some("t2"), Some("t1"), false));
}

#[test]
fn should_request_reverify_rate_limits_on_the_existing_stamp() {
    let now = Utc::now();
    let min = std::time::Duration::from_secs(60);
    // No prior request → request.
    assert!(should_request_reverify(None, now, min));
    // Unparseable → request (defensive).
    assert!(should_request_reverify(Some("nope"), now, min));
    // Within the window → skip (a wave of failures collapses to one re-probe).
    let recent = (now - chrono::Duration::seconds(30)).to_rfc3339();
    assert!(!should_request_reverify(Some(&recent), now, min));
    // Past the window → request again.
    let old = (now - chrono::Duration::seconds(61)).to_rfc3339();
    assert!(should_request_reverify(Some(&old), now, min));
}

#[test]
fn bootstrap_recycle_requires_ready_and_fires_on_due_or_spec_change() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let fresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    let stale = (now - chrono::Duration::minutes(61)).to_rfc3339();
    // Not Ready: never recycle (a Failed bootstrap is gated elsewhere).
    assert!(!bootstrap_recycle_due(
        false,
        Some(2),
        Some(1),
        None,
        None,
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + spec changed → recycle even when fresh — independent of the
    // periodic-refresh flag (a re-pointed backend must always re-bootstrap).
    assert!(bootstrap_recycle_due(
        true,
        Some(2),
        Some(1),
        Some(&fresh),
        None,
        interval,
        false,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + same generation + fresh → keep the finished Job.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&fresh),
        None,
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + same generation + stale + periodic ON → recycle for a fresh listing.
    assert!(bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&stale),
        None,
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + same generation + stale + periodic OFF (default) → do NOT recycle
    // on the timer: one-time bootstrap semantics.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&stale),
        None,
        interval,
        false,
        None,
        None,
        None,
        interval,
        now
    ));
}

// Regression (mass-deletion e2e flake, found shepherding PR #287; latent
// since the periodic-refresh arm existed, first exposed when #278 gave the
// shard CI time): the timed-refresh arm recycled a finished Job whenever
// the timer was due — but `lastRefreshAt` is only stamped when a result is
// CONSUMED (finalize's scan), so any Job whose round trip exceeded
// `refreshInterval` arrived already-stale-by-the-timer and was recycled
// BEFORE finalize could scan it. Load-dependent livelock: rows never
// materialize, the stamp never advances, Jobs churn forever (passes on a
// fast box, times out on a loaded CI runner). The timer may only recycle a
// result that has ALREADY been consumed — lastRefreshAt >= the Job's
// completionTime (the launch-stamp/finalize-stamp discipline).
#[test]
fn refresh_recycle_only_fires_on_an_already_consumed_result() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(30);
    let stale_refresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    let completed_after_refresh = (now - chrono::Duration::seconds(10)).to_rfc3339();
    let completed_before_refresh = (now - chrono::Duration::minutes(10)).to_rfc3339();

    // Timer due, but the finished Job completed AFTER the last consumed
    // scan: its result is unscanned — finalize must win, never the timer.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&stale_refresh),
        Some(&completed_after_refresh),
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Timer due and the result was already consumed (lastRefreshAt is
    // newer than the completion) → recycle for a fresh listing.
    assert!(bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&stale_refresh),
        Some(&completed_before_refresh),
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Never scanned at all: the finished result IS the first scan's input.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        None,
        Some(&completed_after_refresh),
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // No completion info (defensive): preserve the pre-fix timer behavior.
    assert!(bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&stale_refresh),
        None,
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
}

// Regression (#297): the scan-request-token arm must never recycle a
// finished Job whose result has not been consumed yet. Adoption stamps a
// fresh token per wave, so on a busy repository a newer token is routinely
// pending when the Job completes — recycling then throws the Job's listing
// away, `scanRequestHonored` never catches the annotation, and the Job
// churns every ~15-25s for as long as adoption stays hot (observed at 4898
// snapshots). Same consume-then-recycle discipline the timed arm got in
// #287.
#[test]
fn token_recycle_only_fires_on_an_already_consumed_result() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(30);
    let refreshed = (now - chrono::Duration::minutes(5)).to_rfc3339();
    let completed_after_refresh = (now - chrono::Duration::seconds(10)).to_rfc3339();
    let completed_before_refresh = (now - chrono::Duration::minutes(10)).to_rfc3339();
    let token = now.to_rfc3339();

    // Pending token, but the finished Job's result is UNCONSUMED
    // (completed after the last scan): finalize must win — recycling here
    // is THE #297 bug.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&refreshed),
        Some(&completed_after_refresh),
        interval,
        false,
        Some(&token),
        None,
        None,
        interval,
        now
    ));
    // Pending token and the result was already consumed → recycle so the
    // new token gets its fresh listing.
    assert!(bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&refreshed),
        Some(&completed_before_refresh),
        interval,
        false,
        Some(&token),
        None,
        None,
        interval,
        now
    ));
    // Token already retired (== honored) → no recycle, consumed or not.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&refreshed),
        Some(&completed_before_refresh),
        interval,
        false,
        Some(&token),
        Some(&token),
        None,
        interval,
        now
    ));
    // Never scanned at all: the finished result IS the pending token's
    // input — consume it, don't discard it.
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        None,
        Some(&completed_after_refresh),
        interval,
        false,
        Some(&token),
        None,
        None,
        interval,
        now
    ));
    // No Job (the create path passes completion None): the token arm keeps
    // its plain behavior — nothing exists to consume.
    assert!(bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&refreshed),
        None,
        interval,
        false,
        Some(&token),
        None,
        None,
        interval,
        now
    ));
}

// Regression: with no scan-request token (M4), every arm above is byte-identical
// to pre-M4 behavior — this pins that `None` truly is a no-op, not just "usually".
#[test]
fn bootstrap_recycle_due_with_no_token_is_unchanged() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let fresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&fresh),
        None,
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        Some(&fresh),
        None,
        interval,
        false,
        None,
        None,
        None,
        interval,
        now
    ));
}

// The launch-side predicates must keep the rate limit intact: a pending
// token with a fresh attempt stamp does NOT relaunch a bootstrap Job (the
// guard against churning Jobs against an unreachable repository).
#[test]
fn bootstrap_recycle_due_holds_on_pending_token_with_fresh_attempt() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let token = "2026-06-01T00:00:00Z";
    let fresh_attempt = (now - chrono::Duration::minutes(1)).to_rfc3339();
    assert!(!bootstrap_recycle_due(
        true,
        Some(2),
        Some(2),
        None,
        None,
        interval,
        false,
        Some(token),
        None,
        Some(&fresh_attempt),
        interval,
        now
    ));
}
