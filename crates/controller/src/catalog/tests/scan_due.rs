use super::*;

#[test]
fn a_failed_scan_requests_a_rescan_unless_one_is_already_pending() {
    let now = DateTime::parse_from_rfc3339("2026-09-25T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    // No token, or the last one already honored: stamp a fresh one, so the
    // retry does not depend on a generation change or periodicRefresh.
    assert_eq!(
        rescan_token_after_failed_scan(None, None, now).as_deref(),
        Some("2026-09-25T12:00:00+00:00")
    );
    assert!(rescan_token_after_failed_scan(Some("t1"), Some("t1"), now).is_some());
    // A token is still pending: it already re-arms the scan; re-stamping
    // would only churn the annotation (and reset nothing useful).
    assert_eq!(
        rescan_token_after_failed_scan(Some("t2"), Some("t1"), now),
        None
    );
    assert_eq!(rescan_token_after_failed_scan(Some("t2"), None, now), None);
    // The fresh token is itself pending, so scan_due fires on the retry.
    let tok = rescan_token_after_failed_scan(None, None, now).unwrap();
    assert!(scan_requested_pending(Some(&tok), None));
}

#[test]
fn partial_remedy_names_a_cause_specific_fix() {
    let old = partial_remedy(&PartialReason::MoverTooOld);
    assert!(old.contains("mover image"), "{old}");
    let big = partial_remedy(&PartialReason::OverDigestBudget);
    assert!(big.contains("catalog.retain"), "{big}");
    let bad = partial_remedy(&PartialReason::Invalid(
        "digest hashes are not sorted".into(),
    ));
    assert!(
        bad.contains("digest hashes are not sorted"),
        "the cause is quoted: {bad}"
    );
    assert!(bad.contains("retries"), "{bad}");
}

// Regression guard (caught by the catalog_retain e2e): a spec change
// recycles the bootstrap Job for a fresh listing, but the SCAN of that
// result was gated on the timed refresh alone — a tightened
// `catalog.retain` only expired rows at the next refreshInterval, not on
// the edit that asked for it.
#[test]
fn scan_due_fires_on_spec_change_even_when_the_timed_refresh_is_not() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let fresh = (now - chrono::Duration::minutes(5)).to_rfc3339();
    // Spec changed (gen != observed) + fresh stamp → scan NOW, regardless of the
    // periodic-refresh flag (the initial/spec-change scan is always honored).
    assert!(scan_due(
        Some(3),
        Some(2),
        Some(&fresh),
        interval,
        false,
        None,
        None,
        now
    ));
    // Settled generation + fresh stamp → byte-stable, no scan (the
    // status-churn rule).
    assert!(!scan_due(
        Some(3),
        Some(3),
        Some(&fresh),
        interval,
        true,
        None,
        None,
        now
    ));
    // Settled generation + stale stamp + periodic ON → the timed refresh fires.
    let stale = (now - chrono::Duration::minutes(61)).to_rfc3339();
    assert!(scan_due(
        Some(3),
        Some(3),
        Some(&stale),
        interval,
        true,
        None,
        None,
        now
    ));
    // Settled generation + stale stamp + periodic OFF (default) → no timed re-scan.
    assert!(!scan_due(
        Some(3),
        Some(3),
        Some(&stale),
        interval,
        false,
        None,
        None,
        now
    ));
    // Never scanned + periodic OFF → still no timed scan (the initial scan runs on
    // the generation arm, not this timer).
    assert!(!scan_due(
        Some(1),
        Some(1),
        None,
        interval,
        false,
        None,
        None,
        now
    ));
}

// Regression: with no scan-request token (M4), `scan_due` is byte-identical to
// pre-M4 behavior.
#[test]
fn scan_due_with_no_token_is_unchanged() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let stale = (now - chrono::Duration::minutes(61)).to_rfc3339();
    assert!(!scan_due(
        Some(3),
        Some(3),
        Some(&stale),
        interval,
        false,
        None,
        None,
        now
    ));
}

// Unit matrix for `scan_requested_pending`: pure equality retirement, no
// rate limit (Part C of the M4-review fix brief).
#[test]
fn scan_requested_pending_matrix() {
    // No token → never pending.
    assert!(!scan_requested_pending(None, None));
    // Empty-string token (defensive) → never pending.
    assert!(!scan_requested_pending(Some(""), None));
    // Token present, never honored → pending.
    assert!(scan_requested_pending(Some("t1"), None));
    // Token equals the last honored token → retired, not pending.
    assert!(!scan_requested_pending(Some("t1"), Some("t1")));
    // Token differs from the last honored token (a fresh request after a
    // prior one was honored) → pending.
    assert!(scan_requested_pending(Some("t2"), Some("t1")));
}

// Critical regression for the M4 review defect: `scan_due`'s token arm used
// to delegate to the RATE-LIMITED `scan_requested_due`, so the finalize pass
// scanning a just-succeeded, token-driven bootstrap Job would see the very
// `scanRequestAttemptAt` stamp that launched it — still fresh — and refuse to
// scan. That wedged every pending token behind an infinite
// recycle→create→succeed→no-scan loop (bounded churn, unbounded duration;
// `scanRequestHonored` never written). This must fail on the pre-fix `scan_due`
// (which took `attempt_at`/`retry_interval` and OR'd in `scan_requested_due`).
#[test]
fn scan_due_fires_on_pending_token_even_when_the_launch_side_rate_limit_would_hold() {
    let now = Utc::now();
    let interval = std::time::Duration::from_secs(3600);
    let token = "2026-06-01T00:00:00Z";
    let fresh_attempt = (now - chrono::Duration::minutes(1)).to_rfc3339();

    // Sanity: the LAUNCH-side rate-limited predicate correctly holds here —
    // this is exactly what must keep protecting an unreachable repo from Job
    // churn (traced in `bootstrap_recycle_due`/`bootstrap_create_due` below).
    assert!(!scan_requested_due(
        Some(token),
        None,
        Some(&fresh_attempt),
        interval,
        now
    ));
    // But `scan_due` — deciding whether to materialize an ALREADY-COMPLETED
    // listing — must fire anyway: the token is still pending, and this
    // predicate is not the launch gate.
    assert!(scan_due(
        Some(2),
        Some(2),
        None,
        interval,
        false,
        Some(token),
        None,
        now
    ));
}

#[test]
fn scan_requested_due_matrix() {
    let now = Utc::now();
    let retry = std::time::Duration::from_secs(3600);
    let token = "2026-06-01T00:00:00Z";

    // No token at all → never due.
    assert!(!scan_requested_due(None, None, None, retry, now));
    // Empty-string token (defensive; annotation value should never actually be
    // empty, but the predicate must not treat it as pending) → never due.
    assert!(!scan_requested_due(Some(""), None, None, retry, now));
    // Token present, never honored, never attempted → due.
    assert!(scan_requested_due(Some(token), None, None, retry, now));
    // Token equals the last honored token → retired, not due.
    assert!(!scan_requested_due(
        Some(token),
        Some(token),
        None,
        retry,
        now
    ));
    // Token differs from an OLDER honored token → still due (a fresh request
    // after a prior one was honored).
    assert!(scan_requested_due(
        Some(token),
        Some("2026-05-01T00:00:00Z"),
        None,
        retry,
        now
    ));

    // Attempt lexicographically OLDER than the token (a stale attempt predating
    // this request, e.g. from a prior token) → re-arm immediately, due.
    assert!(scan_requested_due(
        Some(token),
        None,
        Some("2026-05-01T00:00:00Z"),
        retry,
        now
    ));
    // Attempt NEWER than the token and still fresh (within retry_interval) →
    // rate-limited, not due.
    let fresh_attempt = (now - chrono::Duration::minutes(5)).to_rfc3339();
    assert!(!scan_requested_due(
        Some(token),
        None,
        Some(&fresh_attempt),
        retry,
        now
    ));
    // Attempt NEWER than the token but stale (>= retry_interval old) → one retry
    // per interval, due again.
    let stale_attempt = (now - chrono::Duration::minutes(61)).to_rfc3339();
    assert!(scan_requested_due(
        Some(token),
        None,
        Some(&stale_attempt),
        retry,
        now
    ));
    // Unparseable attempt → fail open, due.
    assert!(scan_requested_due(
        Some(token),
        None,
        Some("not-a-time"),
        retry,
        now
    ));
}
