//! Part B — when a backend health probe is due, how long one attempt may run,
//! and what the reconciler should do about an in-flight attempt.

use chrono::{DateTime, Utc};
use kopiur_api::common::parse_rfc3339_utc;

/// Whether a backend health probe is due now: the probe is enabled, the
/// repository was previously bootstrapped (`uniqueId` set — a probe of a
/// never-bootstrapped repo is meaningless), and `last_probe_at + interval <= now`
/// (or it has never probed). Keyed on `bootstrapped_before`, NOT on `phase ==
/// Ready`, so the probe keeps firing even after it has raised an alert.
///
/// Reuses [`crate::catalog::refresh_due`] for the timer so the probe and the
/// catalog re-scan share identical, deterministic due-logic.
pub fn health_probe_due(
    bootstrapped_before: bool,
    enabled: bool,
    last_probe_at: Option<&str>,
    interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    enabled && bootstrapped_before && crate::catalog::refresh_due(last_probe_at, interval, now)
}

/// Extra headroom over the bootstrap Job's own deadline before a stamped
/// `probeAttemptAt` is treated as abandoned. Covers the gap between the Job going
/// terminal and the controller finalizing it (a restart, a requeue backoff).
pub const PROBE_ATTEMPT_GRACE_SECS: i64 = 60;

/// The bootstrap Job's `activeDeadlineSeconds`: the user's override, else
/// [`crate::consts::BOOTSTRAP_JOB_DEADLINE_SECS`]. One definition shared by the Job
/// builder and [`probe_attempt_timeout`], so the launch bound and the gate that
/// waits on it can never disagree.
pub fn bootstrap_deadline_seconds(active_deadline_seconds: Option<i64>) -> i64 {
    active_deadline_seconds.unwrap_or(crate::consts::BOOTSTRAP_JOB_DEADLINE_SECS)
}

/// How long a stamped `probeAttemptAt` still means "a probe Job is in flight".
///
/// Derived from the Job's own deadline rather than the probe interval: the
/// interval floor is 30s (and the e2e uses exactly that), so a slow backend would
/// be declared abandoned mid-flight. A bootstrap Job cannot outlive its
/// `activeDeadlineSeconds`, so that plus a grace window is the true upper bound.
pub fn probe_attempt_timeout(active_deadline_seconds: i64) -> std::time::Duration {
    std::time::Duration::from_secs(
        active_deadline_seconds
            .saturating_add(PROBE_ATTEMPT_GRACE_SECS)
            .max(1) as u64,
    )
}

/// Whether a probe Job launched at `attempt_at` is still plausibly in flight.
///
/// **Fails OPEN**: an absent or unparseable stamp reads as "not pending", so a
/// malformed value can never wedge the probe forever. This controller is the only
/// writer of the field, mirroring [`crate::catalog::scan_requested_due`]'s
/// reasoning.
pub fn probe_attempt_pending(
    attempt_at: Option<&str>,
    timeout: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    let Some(raw) = attempt_at else {
        return false;
    };
    let Some(started) = parse_rfc3339_utc(raw) else {
        return false;
    };
    let Ok(timeout) = chrono::Duration::from_std(timeout) else {
        return false;
    };
    started + timeout > now
}

/// What the backend health probe wants from this reconcile pass.
///
/// A closed enum so both reconcilers stay symmetric and a new variant cannot
/// compile until every arm accounts for it (CLAUDE.md "type-safety end-to-end").
/// It replaces the bare `probe_due` bool, whose single value had to serve two
/// incompatible questions — "should I launch a probe?" and "is this finished Job
/// my probe's result?" — which is precisely how #273 happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeAction {
    /// Nothing to do: disabled, never bootstrapped, not `Ready`, or not yet due.
    Idle,
    /// A probe is due and none is in flight — (re)launch the bootstrap Job.
    Launch,
    /// A probe Job was launched and its result has not been finalized yet. The
    /// finished Job MUST be allowed through to `finalize_*` — recycling it here is
    /// the #273 livelock.
    AwaitingResult,
}

impl ProbeAction {
    /// Whether this pass should launch (or recycle-then-relaunch) a probe Job.
    pub fn launches(self) -> bool {
        match self {
            Self::Launch => true,
            Self::Idle | Self::AwaitingResult => false,
        }
    }

    /// Whether a finished bootstrap Job observed on this pass is *this probe's*
    /// result, and must therefore be finalized as a probe rather than recycled.
    pub fn awaits_result(self) -> bool {
        match self {
            Self::AwaitingResult => true,
            Self::Idle | Self::Launch => false,
        }
    }
}

/// Decide what the probe wants from this pass.
///
/// **The #273 fix, and the mirror image of [`crate::catalog::scan_requested_pending`].**
/// That doc comment warns against using the *rate-limited launch* predicate at
/// *finalize* time. This is the converse hazard: `lastProbeAt` is a *finalize-side*
/// stamp, and gating the *launch-side* recycle on it alone means the gate deletes
/// every Job whose completion would have cleared it — so `finalize_*` (the only
/// writer of `lastProbeAt`) is unreachable and the probe recycles its Job forever.
/// The launch-side stamp `probeAttemptAt` is what breaks that cycle.
///
/// `phase_is_ready` is load-bearing twice over. It stops a probe from racing a real
/// (re-)bootstrap — mirroring [`crate::catalog::bootstrap_recycle_due`]'s own
/// `if !phase_is_ready { return false }` guard, which the probe arm was missing —
/// and it stops a terminally-`Failed` repository's lingering Job from being re-read
/// as a probe, which would flip it back to `Ready` (see `finalize_probe_failure`).
/// It does NOT weaken [`health_probe_due`]'s deliberate "keyed on
/// `bootstrapped_before`, not `phase == Ready`" property: a repository that has
/// raised an alert *stays* `Ready` by design, so it keeps probing.
#[allow(clippy::too_many_arguments)]
pub fn probe_action(
    phase_is_ready: bool,
    bootstrapped_before: bool,
    enabled: bool,
    last_probe_at: Option<&str>,
    probe_attempt_at: Option<&str>,
    interval: std::time::Duration,
    attempt_timeout: std::time::Duration,
    now: DateTime<Utc>,
) -> ProbeAction {
    if !(enabled && bootstrapped_before && phase_is_ready) {
        return ProbeAction::Idle;
    }
    if probe_attempt_pending(probe_attempt_at, attempt_timeout, now) {
        return ProbeAction::AwaitingResult;
    }
    if health_probe_due(bootstrapped_before, enabled, last_probe_at, interval, now) {
        return ProbeAction::Launch;
    }
    ProbeAction::Idle
}
