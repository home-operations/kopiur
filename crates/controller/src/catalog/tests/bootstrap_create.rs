use super::*;

#[test]
fn bootstrap_create_due_holds_on_pending_token_with_fresh_attempt() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let token = "2026-06-01T00:00:00Z";
    let fresh_attempt = (now - chrono::Duration::minutes(1)).to_rfc3339();
    assert!(!bootstrap_create_due(
        true,
        Some(2),
        Some(2),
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

// Regression guard for the TTL-reap loop: when the kube TTL controller
// deletes the finished bootstrap Job before the refresh interval elapses,
// the no-Job path must NOT re-create it — otherwise the Job TTL (default
// 1h) silently overrides `catalog.refreshInterval`.
#[test]
fn bootstrap_create_after_ttl_reap_waits_for_the_refresh_interval() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let fresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    let stale = (now - chrono::Duration::minutes(61)).to_rfc3339();
    // Not Ready → always proceed (first bootstrap / failure retry), regardless
    // of the periodic flag.
    assert!(bootstrap_create_due(
        false,
        Some(1),
        None,
        None,
        interval,
        false,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + same generation + fresh scan → HOLD: the reaped Job must not
    // come back until the refresh is due.
    assert!(!bootstrap_create_due(
        true,
        Some(2),
        Some(2),
        Some(&fresh),
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + refresh due + periodic ON → re-create for a fresh listing.
    assert!(bootstrap_create_due(
        true,
        Some(2),
        Some(2),
        Some(&stale),
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + refresh due + periodic OFF (default) → HOLD: no timed re-create.
    assert!(!bootstrap_create_due(
        true,
        Some(2),
        Some(2),
        Some(&stale),
        interval,
        false,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready + spec changed → re-create even when fresh (independent of the flag).
    assert!(bootstrap_create_due(
        true,
        Some(3),
        Some(2),
        Some(&fresh),
        interval,
        false,
        None,
        None,
        None,
        interval,
        now
    ));
    // Ready but never stamped + periodic ON → defensive re-run.
    assert!(bootstrap_create_due(
        true,
        Some(2),
        Some(2),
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

// Regression: with no scan-request token (M4), `bootstrap_create_due` is
// byte-identical to pre-M4 behavior.
#[test]
fn bootstrap_create_due_with_no_token_is_unchanged() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let fresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    assert!(!bootstrap_create_due(
        true,
        Some(2),
        Some(2),
        Some(&fresh),
        interval,
        true,
        None,
        None,
        None,
        interval,
        now
    ));
}
