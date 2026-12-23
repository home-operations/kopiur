//! When to scan: the periodic-refresh timer, the on-demand rescan token, the
//! re-verify request, and the bootstrap recycle/create gates built on them.

use chrono::{DateTime, Utc};

use kopiur_api::common::CatalogBounds;

/// `true` when a catalog scan is due: never scanned, an unparseable stamp
/// (defensive — we wrote it), or `last_refresh_at + interval <= now`.
pub fn refresh_due(
    last_refresh_at: Option<&str>,
    interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    let Some(raw) = last_refresh_at else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(raw) else {
        return true;
    };
    let Ok(interval) = chrono::Duration::from_std(interval) else {
        return true;
    };
    last.with_timezone(&Utc) + interval <= now
}

/// What a `reverify-requested-at` token asks of the repository on this pass.
/// See [`reverify_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReverifyRequest {
    /// Nothing to do: no token, an already-honored one, or a phase where a
    /// forced re-run would bypass a gate that must hold (see [`reverify_request`]).
    None,
    /// A `Ready` repository: force a STRICT re-connect now, bypassing the
    /// refresh timer and the gentle health probe (a `Snapshot`'s nudge, #345).
    ReProbe,
    /// A terminally-`Failed` repository: the human's explicit "try again"
    /// (#830). Replace the parked terminal result with one fresh STRICT
    /// bootstrap; a repeat failure parks `Failed` again, visibly.
    RetryTerminal,
}

impl ReverifyRequest {
    /// Whether this request forces a bootstrap re-run this pass.
    pub fn forces_run(self) -> bool {
        match self {
            ReverifyRequest::ReProbe | ReverifyRequest::RetryTerminal => true,
            ReverifyRequest::None => false,
        }
    }
}

/// Decide what a `reverify-requested-at` token asks for. **Pure.**
///
/// The loop guard is token equality with the last one honored
/// (`status.lastReverifyAt`, stamped when a Job launches for it, or by the
/// in-process connect that consumed it): an honored token is inert forever.
///
/// Exhaustive over the phase:
/// - `Ready` → [`ReverifyRequest::ReProbe`].
/// - `Failed` → [`ReverifyRequest::RetryTerminal`], but only for a token stamped
///   AFTER the repository went terminal (`failed_since`, the `Stalled=True`
///   transition). A terminal failure is deliberately sticky so it stays visible
///   (an `Unknown`/`Locked` verdict must not loop silently), and only a spec or
///   credential edit used to reopen it — leaving a repository whose failure was
///   a transient the classifier did not recognise stuck until the Job TTL (issue
///   #830). The token is the human's explicit retry button; the freshness check
///   keeps an older, never-honored automated nudge (the `Snapshot` reconciler
///   only writes while `Ready`) from firing a retry nobody asked for. A token that
///   is not an RFC3339 stamp can only have been written by hand, so it counts as
///   fresh.
/// - `Degraded` → `None`: the breaker already retries on its backoff, and a
///   token must not bypass that backoff.
/// - `Pending`/`Initializing`/unknown → `None`: a bootstrap is already due or
///   in flight.
pub fn reverify_request(
    token: Option<&str>,
    honored: Option<&str>,
    phase: Option<&kopiur_api::RepositoryPhase>,
    failed_since: Option<&str>,
) -> ReverifyRequest {
    use kopiur_api::RepositoryPhase as P;
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return ReverifyRequest::None;
    };
    if Some(token) == honored {
        return ReverifyRequest::None;
    }
    match phase {
        Some(P::Ready) => ReverifyRequest::ReProbe,
        Some(P::Failed) if token_after(token, failed_since) => ReverifyRequest::RetryTerminal,
        Some(P::Failed | P::Degraded | P::Pending | P::Initializing | P::Unknown(_)) | None => {
            ReverifyRequest::None
        }
    }
}

/// When the repository went terminal: the `Stalled=True` condition's
/// `lastTransitionTime` (RFC3339), the `failed_since` [`reverify_request`] reads.
/// `None` when no such condition is recorded. **Pure.**
pub fn stalled_since(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<String> {
    conditions
        .iter()
        // A standing child rejection (#887) is not the repository going
        // terminal: the operator is still retrying it.
        .find(|c| {
            c.type_ == kopiur_api::consts::STALLED_CONDITION
                && c.status == "True"
                && !crate::io::is_child_rejection(c)
        })
        .map(|c| c.last_transition_time.0.to_string())
}

/// Whether `token` was stamped after `since`. Either side unparseable (a
/// hand-written token, a missing transition time) counts as "after".
fn token_after(token: &str, since: Option<&str>) -> bool {
    let parse = |raw: &str| DateTime::parse_from_rfc3339(raw).ok();
    match (parse(token), since.and_then(parse)) {
        (Some(token), Some(since)) => token > since,
        (Some(_) | None, _) => true,
    }
}

/// Whether a `catalog-scan-requested-at` token is still PENDING: present,
/// non-empty, and not yet retired by TOKEN EQUALITY against `honored`
/// (`status.catalog.scanRequestHonored`). Pure equality retirement — NO rate
/// limit.
///
/// This is the predicate [`scan_due`]'s token arm uses (deliberately NOT
/// [`scan_requested_due`]): `scan_due` decides whether an ALREADY-COMPLETED
/// bootstrap/listing gets materialized into the catalog, and that decision
/// must never be gated on the launch-side attempt stamp. [`bootstrap_recycle_due`]/
/// [`bootstrap_create_due`] write `scanRequestAttemptAt` the moment they launch a
/// Job for a pending token; if `scan_due`'s finalize-time check reused that same
/// rate-limited predicate, it would see its OWN just-written, still-fresh stamp
/// and refuse to scan — wedging the request forever behind a
/// recycle→create→succeed→no-scan loop that repeats every retry interval without
/// ever honoring it. Retirement still happens exactly once: [`scan`](super::scan) writes
/// `scanRequestHonored` in the SAME pass that scans, so the next reconcile's
/// `token != honored` check is immediately false.
pub fn scan_requested_pending(token: Option<&str>, honored: Option<&str>) -> bool {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return false;
    };
    Some(token) != honored
}

/// The scan-request token to stamp after a catalog scan FAILED, or `None` when
/// one is already pending (#476 review).
///
/// A scan runs after the reconcile has already written `observedGeneration`, so a
/// failed scan (e.g. `CatalogExpiryIncomplete` mid-reclaim, or a LIST error)
/// would otherwise never be retried: [`scan_due`]'s generation arm is spent, and
/// with `periodicRefresh` off (the default) nothing else fires until the next spec
/// edit. Stamping a fresh `catalog-scan-requested-at` token reuses the on-demand
/// path — [`scan_requested_pending`] re-arms `scan_due`, and on the Job path
/// [`scan_requested_due`] relaunches the bootstrap under its existing rate limit —
/// and the next successful scan retires it via `scanRequestHonored` as usual. A
/// still-pending token already does all of that, so it is left untouched. Pure.
pub fn rescan_token_after_failed_scan(
    token: Option<&str>,
    honored: Option<&str>,
    now: DateTime<Utc>,
) -> Option<String> {
    (!scan_requested_pending(token, honored)).then(|| now.to_rfc3339())
}

/// Whether a pending scan-request token should be allowed to LAUNCH a new
/// bootstrap/scan attempt NOW — [`scan_requested_pending`] plus a rate limit on
/// top. Used only by [`bootstrap_recycle_due`]/[`bootstrap_create_due`] (which
/// decide whether to recreate a bootstrap Job against a possibly-unreachable
/// backend); [`scan_due`] uses the un-rate-limited [`scan_requested_pending`]
/// instead — see its doc for why conflating the two wedges the token forever.
///
/// True iff [`scan_requested_pending`] AND the rate limit allows a launch now:
/// `attempt_at` is `None`, OR `attempt_at` sorts lexicographically before
/// `token` (a NEWER token than the last attempt re-arms immediately — RFC3339
/// timestamps sort chronologically), OR the previous attempt for THIS token is
/// stale (`now - parse(attempt_at) >= retry_interval`: one retry per interval).
/// An unparseable `attempt_at` is treated as absent (fail open — this code is
/// the only writer of that field, so a parse failure means "never attempted",
/// not "malformed forever").
pub fn scan_requested_due(
    token: Option<&str>,
    honored: Option<&str>,
    attempt_at: Option<&str>,
    retry_interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    if !scan_requested_pending(token, honored) {
        return false;
    }
    // `scan_requested_pending` returning `true` guarantees `token` is `Some`
    // and non-empty.
    let token = token.unwrap_or_default();
    let Some(attempt_at) = attempt_at else {
        return true;
    };
    if attempt_at < token {
        return true;
    }
    let Ok(attempt) = DateTime::parse_from_rfc3339(attempt_at) else {
        return true;
    };
    let Ok(interval) = chrono::Duration::from_std(retry_interval) else {
        return true;
    };
    attempt.with_timezone(&Utc) + interval <= now
}

/// Whether a `Snapshot` should (re)write the reverify-request annotation. Rate
/// limited via the existing timestamp (shared across `Snapshot`s) so a wave of
/// failures forces at most one re-probe per `min_interval`. Absent/unparseable ⇒ yes.
pub fn should_request_reverify(
    existing: Option<&str>,
    now: DateTime<Utc>,
    min_interval: std::time::Duration,
) -> bool {
    let Some(raw) = existing else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(raw) else {
        return true;
    };
    let Ok(min_interval) = chrono::Duration::from_std(min_interval) else {
        return true;
    };
    last.with_timezone(&Utc) + min_interval <= now
}

/// The steady-state requeue for a Ready repository: the usual 5 minutes, or — only
/// when `periodicRefresh` is on — the catalog refresh interval when the user asked
/// for a faster re-scan cadence (otherwise a sub-5m `refreshInterval` would silently
/// never fire on time). With periodic refresh off, the interval is inert, so we stay
/// at the 5-minute liveness cadence.
pub fn reconcile_interval(catalog: Option<&CatalogBounds>) -> std::time::Duration {
    let base = std::time::Duration::from_secs(300);
    if CatalogBounds::periodic_refresh_enabled(catalog) {
        base.min(CatalogBounds::effective_refresh_interval(catalog))
    } else {
        base
    }
}

/// `true` when a *finished* bootstrap Job should be deleted so the next
/// reconcile re-runs it with a fresh `snapshot list`: the repository is `Ready`
/// and either the catalog refresh is due or the spec changed since the result
/// was taken (`generation != observedGeneration` — a re-pointed backend must
/// re-bootstrap, not keep reporting the old repository's identity).
#[allow(clippy::too_many_arguments)]
pub fn bootstrap_recycle_due(
    phase_is_ready: bool,
    generation: Option<i64>,
    observed_generation: Option<i64>,
    last_refresh_at: Option<&str>,
    job_completed_at: Option<&str>,
    interval: std::time::Duration,
    periodic_enabled: bool,
    scan_requested_token: Option<&str>,
    scan_requested_honored: Option<&str>,
    scan_requested_attempt_at: Option<&str>,
    scan_requested_retry_interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    if !phase_is_ready {
        return false;
    }
    if generation != observed_generation {
        return true;
    }
    // The timed refresh arm only fires when periodic refresh is opted in; otherwise a
    // succeeded bootstrap is never recycled on a timer (one-time bootstrap semantics).
    //
    // It additionally requires the finished Job's result to have been CONSUMED
    // already (`lastRefreshAt` >= the Job's `completionTime`): `lastRefreshAt`
    // is only stamped by finalize's scan, so recycling on the bare timer ate
    // any result whose Job round trip exceeded `refreshInterval` — the fresh
    // result arrived already-stale-by-the-timer, was recycled before finalize
    // could scan it, and the stamp never advanced: a load-dependent livelock
    // (Jobs churn forever, discovered rows never materialize) that only showed
    // on slow CI runners. Same launch-stamp/finalize-stamp discipline as the
    // scan-request token's `scanRequestAttemptAt`.
    //
    // The token arm uses the RATE-LIMITED `scan_requested_due` (not
    // `scan_requested_pending`): this predicate decides whether to recycle a
    // finished Job so a NEW one gets launched, and a pending token against an
    // unreachable backend must not do that on every reconcile — see
    // `scan_requested_pending`'s doc for the full rationale of the split. Fires
    // regardless of `periodic_enabled` — an on-demand request must not depend on
    // an opt-in feature the user may not have set.
    //
    // The token arm ALSO requires the finished result to have been consumed
    // (#297): adoption stamps a fresh token per wave, and on a busy repository
    // (thousands of candidates, several policies racing) a newer token is
    // routinely pending by the time the Job completes. Without this guard the
    // finished Job was deleted BEFORE finalize could scan its result — the work
    // was discarded, `scanRequestHonored` never caught up to the annotation,
    // and the Job recycled every ~15-25s for as long as adoption stayed hot.
    // Consume-then-recycle: finalize scans the result (and retires the token it
    // saw); a still-newer token then recycles on the NEXT pass, so every Job's
    // listing counts and each token still gets its fresh scan.
    (periodic_enabled
        && refresh_due(last_refresh_at, interval, now)
        && result_already_consumed(last_refresh_at, job_completed_at))
        || (scan_requested_due(
            scan_requested_token,
            scan_requested_honored,
            scan_requested_attempt_at,
            scan_requested_retry_interval,
            now,
        ) && result_already_consumed(last_refresh_at, job_completed_at))
}

/// Whether a finished bootstrap Job's result has already been scanned into the
/// catalog: `last_refresh_at` (stamped by finalize's scan) is at or after the
/// Job's `completionTime`. `last_refresh_at: None` with a finished Job means
/// the result IS the first scan's input — not consumed. Missing/unparseable
/// completion info fails open to "consumed" (the pre-fix timer behavior):
/// this fn is a recycle GUARD, and failing open only re-permits the old
/// recycle, never blocks finalize.
fn result_already_consumed(last_refresh_at: Option<&str>, job_completed_at: Option<&str>) -> bool {
    let Some(completed) = job_completed_at else {
        return true;
    };
    let Ok(completed) = DateTime::parse_from_rfc3339(completed) else {
        return true;
    };
    let Some(refreshed) = last_refresh_at else {
        return false;
    };
    match DateTime::parse_from_rfc3339(refreshed) {
        Ok(refreshed) => refreshed >= completed,
        // An unparseable stamp is "never scanned" (this code writes the field,
        // so garbage means absent): the result is unconsumed.
        Err(_) => false,
    }
}

/// `true` when a fresh repository listing should actually be SCANNED into the
/// catalog (materialize/expire discovered rows): the timed refresh is due, OR
/// the spec changed since the last reconciled generation, OR a
/// `catalog-scan-requested-at` token is pending ([`scan_requested_pending`]).
/// The generation arm is load-bearing for `catalog.retain` edits: a tightened
/// `perIdentity` recycles the bootstrap Job for a fresh listing
/// ([`bootstrap_recycle_due`]'s own generation arm), but gating the scan on
/// `refresh_due` alone then threw that fresh result away — the over-cap rows
/// only expired at the NEXT timed refresh (up to `refreshInterval` later), not
/// on the spec change that asked for it. The caller passes the PRE-reconcile
/// `status.observedGeneration` (the cached object), so the scan runs exactly
/// once per spec change. `scan_requested_token`/`_honored` are the live
/// annotation + status fields (`None` behaves byte-identically to before this
/// arm existed).
///
/// Deliberately [`scan_requested_pending`] (equality-retirement only, NO rate
/// limit), NOT [`scan_requested_due`]: this predicate gates scanning a listing
/// that ALREADY EXISTS (in-process, or from an already-succeeded bootstrap
/// Job), not launching new work against a possibly-unreachable backend — see
/// [`scan_requested_pending`]'s doc for why reusing the rate-limited predicate
/// here would wedge every pending token behind the launch-side attempt stamp.
#[allow(clippy::too_many_arguments)]
pub fn scan_due(
    generation: Option<i64>,
    observed_generation: Option<i64>,
    last_refresh_at: Option<&str>,
    interval: std::time::Duration,
    periodic_enabled: bool,
    scan_requested_token: Option<&str>,
    scan_requested_honored: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    if generation != observed_generation {
        return true;
    }
    // The initial scan runs on the generation arm above (first reconcile, spec change);
    // the timed re-scan only fires when periodic refresh is opted in.
    (periodic_enabled && refresh_due(last_refresh_at, interval, now))
        || scan_requested_pending(scan_requested_token, scan_requested_honored)
}

/// `true` when the *no-Job* path may (re-)create the bootstrap Job. The finished
/// Job normally lingers until [`bootstrap_recycle_due`] recycles it — but the
/// kube TTL controller can reap it first (`ttlSecondsAfterFinished`), and an
/// unconditional re-create on that wake would pin the catalog refresh cadence to
/// the Job TTL instead of `catalog.refreshInterval`. So: a repo that is not yet
/// `Ready` always proceeds (first bootstrap / failure retry), and a `Ready` repo
/// proceeds only when the same recycle predicate says a re-run is warranted
/// (refresh due, or the spec changed since the last result was taken).
///
/// Deliberate: a `Failed`/`Degraded` mover-bootstrapped repo keeps re-trying on
/// the Job-TTL cadence (default 1h) — a bounded, infrequent retry against a
/// backend that may have been fixed out-of-band (creds repaired, bucket
/// created). Unlike re-running *succeeded* work this converges, and the
/// in-process filesystem path's stricter `terminal_gate_holds` hard-stop keys
/// on a credential `resourceVersion` the mover path does not pin (yet).
#[allow(clippy::too_many_arguments)]
pub fn bootstrap_create_due(
    phase_is_ready: bool,
    generation: Option<i64>,
    observed_generation: Option<i64>,
    last_refresh_at: Option<&str>,
    interval: std::time::Duration,
    periodic_enabled: bool,
    scan_requested_token: Option<&str>,
    scan_requested_honored: Option<&str>,
    scan_requested_attempt_at: Option<&str>,
    scan_requested_retry_interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    if !phase_is_ready {
        return true;
    }
    bootstrap_recycle_due(
        true,
        generation,
        observed_generation,
        last_refresh_at,
        // No Job exists on this branch, so there is no unconsumed result to
        // protect — the timer arm keeps its plain refresh_due behavior.
        None,
        interval,
        periodic_enabled,
        scan_requested_token,
        scan_requested_honored,
        scan_requested_attempt_at,
        scan_requested_retry_interval,
        now,
    )
}
