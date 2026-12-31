//! Part B — folding a probe result (success or classified failure) into the
//! `BackendReachable` condition, `status.health`, and the Warning event.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::repository::RepositoryHealthStatus;
use kopiur_kopia::KopiaErrorClass;

use super::{breaker_action, breaker_open_message, breaker_reason};

use crate::consts::{
    BACKEND_REACHABLE_CONDITION, BACKEND_REACHABLE_REASON, BACKEND_UNREACHABLE_REASON,
    CHECK_BACKEND_ACTION, PROBE_DEADLINE_EXCEEDED_REASON, RAISE_BOOTSTRAP_DEADLINE_ACTION,
    REPOSITORY_VANISHED_REASON, VERIFY_BACKEND_ACTION,
};
use crate::io;

/// How a failing probe is classified — the load-bearing distinction the user
/// demanded before anything destructive is ever even *suggested*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailureKind {
    /// Backend reachable, kopia format blob absent (`RepositoryNotInitialized`) —
    /// a candidate *vanished* repository. Still only an alert.
    Vanished,
    /// Backend unreachable, mount/path missing, or auth/lock failed — NOT a
    /// confirmed wipe. kopiur never treats it as one.
    Unreachable,
    /// The probe/bootstrap Job was killed by its `activeDeadlineSeconds` before
    /// kopia could report a verdict (issue #414): the backend may be reachable
    /// but SLOW — a cold-cache `kopia repository connect` scales with
    /// index-blob count. Counts toward the breaker threshold (a repository
    /// that cannot be confirmed healthy pauses backups/replication), but
    /// maintenance keeps running: index compaction is the cure
    /// (`maintenance_may_proceed`), and the retry deadline escalates.
    TimedOut,
    /// A kopia server refused the login. Not an outage: it answered, and only
    /// another password or another account changes the answer.
    LoginRefused,
    /// A kopia server presents a certificate this repository does not trust. Not an
    /// outage either, and possibly somebody else's server.
    CertificateUntrusted,
}

impl ProbeFailureKind {
    /// The stable metric-label value (`vanished` / `unreachable` /
    /// `timed_out`), shared by the `kopiur_repository_health_probe_failures`
    /// `outcome` label and the `kopiur_repository_breaker_trips` `probe_kind`
    /// label so dashboards join the two on identical values.
    pub fn label(self) -> &'static str {
        match self {
            ProbeFailureKind::Vanished => "vanished",
            ProbeFailureKind::Unreachable => "unreachable",
            ProbeFailureKind::TimedOut => "timed_out",
            ProbeFailureKind::LoginRefused => "login_refused",
            ProbeFailureKind::CertificateUntrusted => "certificate_untrusted",
        }
    }

    /// How many of these in a row count, given the configured `failureThreshold`.
    /// The threshold is there for blips, and a server that answers with a refusal is
    /// none: waiting for two more of them would only leave a `Ready` repository whose
    /// every backup fails.
    pub fn failure_threshold(self, configured: i64) -> i64 {
        match self {
            ProbeFailureKind::Vanished
            | ProbeFailureKind::Unreachable
            | ProbeFailureKind::TimedOut => configured,
            ProbeFailureKind::LoginRefused | ProbeFailureKind::CertificateUntrusted => 1,
        }
    }
}

/// Classify a [`crate::io::BootstrapFailure`] as the unified backend sensor's
/// failure kind — the ONE place the mapping lives (it was four hand-copied
/// two-way collapses across the twins before #414). Exhaustive: only the two
/// genuine "the backend answered and holds no repository" sentinels
/// (`RepositoryNotInitialized` and its #435 sibling
/// `RepositoryReinitializeBlocked`) may read as *vanished*
/// (a wrong "absent" here could, in a future auto-recreate, be catastrophic),
/// only a Job-deadline kill reads as *timed out*, a kopia server's own refusals
/// keep their names, and everything else is the conservative *unreachable*.
pub fn probe_failure_kind(failure: &crate::io::BootstrapFailure) -> ProbeFailureKind {
    use crate::io::BootstrapFailure;
    match failure {
        BootstrapFailure::RepositoryNotInitialized => ProbeFailureKind::Vanished,
        // #435: the same observation (an answering backend with no repository),
        // only with a different reason for declining to create one. The probe's
        // `RepositoryVanished` copy is exactly right for it.
        BootstrapFailure::RepositoryReinitializeBlocked { .. } => ProbeFailureKind::Vanished,
        BootstrapFailure::JobDeadlineExceeded { .. } => ProbeFailureKind::TimedOut,
        BootstrapFailure::Backend { class, .. } => match class {
            KopiaErrorClass::ServerAccessDenied => ProbeFailureKind::LoginRefused,
            KopiaErrorClass::ServerCertificateUntrusted => ProbeFailureKind::CertificateUntrusted,
            KopiaErrorClass::RepositoryUnavailable
            | KopiaErrorClass::AuthFailure
            | KopiaErrorClass::AccessDenied
            | KopiaErrorClass::PermissionDenied
            | KopiaErrorClass::NotFound
            | KopiaErrorClass::Locked
            | KopiaErrorClass::SourceError
            | KopiaErrorClass::UnsupportedOnServer
            | KopiaErrorClass::Unknown => ProbeFailureKind::Unreachable,
        },
        BootstrapFailure::JobFailedWithoutResult { .. }
        | BootstrapFailure::Seed { .. }
        | BootstrapFailure::SeedMoverTooOld
        | BootstrapFailure::InternalInconsistency { .. } => ProbeFailureKind::Unreachable,
    }
}

/// A Warning event produced by the probe (machine `reason`, remediation `action`,
/// human `message`).
pub struct ProbeWarning {
    /// Machine-readable reason (e.g. `RepositoryVanished`).
    pub reason: &'static str,
    /// Remediation hint carried as the event `action`.
    pub action: &'static str,
    /// Human-readable message for `kubectl describe`.
    pub message: String,
}

/// The result of folding a probe outcome into a repository's health state: the
/// updated `conditions` array (always — to fold into the next status patch), the
/// new `health` status sub-object to pin, and (only on a transition) the Warning
/// event to publish.
pub struct ProbeUpdate {
    /// Conditions with `BackendReachable` upserted in place (order-stable).
    pub conditions: Vec<Condition>,
    /// The `status.health` sub-object to write (counters + timestamps).
    pub health: RepositoryHealthStatus,
    /// `Some` only when the alert state *transitions* (first crossing of the
    /// failure threshold, or a change of failure reason) — fired once per episode.
    pub event: Option<ProbeWarning>,
}

/// Fold a **successful** probe into the health state: `BackendReachable=True`,
/// stamp `lastProbeAt`/`lastHealthyAt`, and reset the failure debounce. Phase is
/// the caller's concern and stays `Ready`.
pub fn reconcile_probe_success(
    existing: &[Condition],
    now: &str,
    generation: Option<i64>,
) -> ProbeUpdate {
    let conditions = io::upsert_condition(
        existing,
        BACKEND_REACHABLE_CONDITION,
        true,
        BACKEND_REACHABLE_REASON,
        "the last health probe reached the backend and the repository is present",
        generation,
    );
    ProbeUpdate {
        conditions,
        health: RepositoryHealthStatus {
            last_probe_at: Some(now.to_string()),
            last_healthy_at: Some(now.to_string()),
            consecutive_probe_failures: None,
            first_failure_at: None,
            probe_attempt_at: None,
            last_failed_connect: None,
            last_early_connect_at: None,
        },
        event: None,
    }
}

/// The `status.health` merge-patch fragment for a **successful** probe. Emits
/// explicit JSON `null` for the two failure-debounce fields so an RFC 7386 merge
/// patch actually CLEARS them: a `None` would be `skip_serializing_if`-elided and
/// leave the prior failing streak in the stored object, which re-fires the loud
/// alert on the very next single failure (defeating `failureThreshold`). Use this
/// instead of serializing [`reconcile_probe_success`]'s `health` directly.
pub fn probe_success_health_patch(now: &str) -> serde_json::Value {
    serde_json::json!({
        "lastProbeAt": now,
        "lastHealthyAt": now,
        "consecutiveProbeFailures": serde_json::Value::Null,
        "firstFailureAt": serde_json::Value::Null,
        // Retire the launch-side attempt stamp: this probe's result is now recorded,
        // so the next pass must read `Idle`/`Launch`, never `AwaitingResult` (#273).
        "probeAttemptAt": serde_json::Value::Null,
    })
}

/// The `status.health` merge-patch fragment for a **failing** probe.
///
/// [`reconcile_probe_failure`] returns a typed [`RepositoryHealthStatus`], and every
/// field is `skip_serializing_if = "Option::is_none"` — so serializing it directly
/// can never CLEAR `probeAttemptAt`; the `None` is simply elided and the stale stamp
/// survives in the stored object, leaving the repository stuck `AwaitingResult` until
/// the timeout and making the *next* finished Job read as a probe. Emits the explicit
/// RFC 7386 null the merge needs. Success twin: [`probe_success_health_patch`].
pub fn probe_failure_health_patch(health: &RepositoryHealthStatus) -> serde_json::Value {
    let mut value = serde_json::to_value(health).unwrap_or_else(|_| serde_json::json!({}));
    value["probeAttemptAt"] = serde_json::Value::Null;
    value
}

/// The `status.health` merge-patch fragment written when a bootstrap Job is
/// **launched**: stamps `probeAttemptAt` for a probe-style launch, or explicitly
/// clears it for any other launch.
///
/// Clearing is not optional. A strict relaunch (spec change, reverify) that merely
/// *left* a stale stamp alone would have its result re-read as a probe on the next
/// pass — fabricating `lastHealthyAt` from a connect no probe requested, and (worse)
/// routing a genuine bootstrap failure into `finalize_probe_failure`, which under
/// `onFailure: Alert` (or below the threshold) writes `phase: Ready`. Writing
/// `now | null` at the single launch site kills that whole class at the source.
pub fn probe_attempt_health_patch(launched_at: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "probeAttemptAt": match launched_at {
            Some(now) => serde_json::Value::String(now.to_string()),
            None => serde_json::Value::Null,
        },
    })
}

/// Whether the repository's `BackendReachable` condition is currently `True`.
/// An absent condition reads as *not* True — the unified success fold then
/// writes it once (converging to True), so absence never persists past one
/// successful finalize.
pub fn backend_reachable_true(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .is_some_and(|c| c.status == "True")
}

/// Why [`success_fold`] decided a successful bootstrap finalize must write
/// probe-health state. A closed enum so tests (and log lines) can name the
/// exact trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuccessFoldReason {
    /// This finalize is a probe run's own result. Always written — a probe
    /// consumes (deletes) its Job exactly once, so this can never re-run on the
    /// same result.
    Probe,
    /// First successful strict finalize with no `lastProbeAt` on record: seed
    /// the stamp so `health_probe_due` (which fires when `lastProbeAt` is
    /// `None`) does not launch a redundant probe Job fleet-wide right after the
    /// default-on upgrade — the strict connect that just succeeded IS a fresh
    /// backend verdict.
    Seed,
    /// A failure streak is recorded (or the `BackendReachable` condition is not
    /// `True`): any successful strict connect is proof the backend is healthy
    /// again, so heal the stale state. This is what closes the breaker after a
    /// `Degraded` repository re-connects (M4).
    Heal,
}

/// The pieces a successful finalize folds into its status patch when
/// [`success_fold`] says a write is warranted.
pub struct SuccessFold {
    /// Why the write is happening (probe result / seeding / healing).
    pub reason: SuccessFoldReason,
    /// The `status.health` merge-patch fragment — [`probe_success_health_patch`],
    /// which stamps `lastProbeAt`/`lastHealthyAt` and emits the explicit RFC 7386
    /// nulls that clear the failure debounce and retire `probeAttemptAt`.
    pub health_patch: serde_json::Value,
}

/// Decide whether a **successful** bootstrap finalize (probe or strict) should
/// fold probe-success health state into its status patch — and refuse when it
/// would change nothing.
///
/// **The refusal is the load-bearing part.** The strict-bootstrap success arm
/// re-runs on EVERY reconcile while the finished bootstrap Job lingers (~1h
/// TTL), and its status write is guarded by `patch_status_if_changed`: the
/// steady-state pass must be a byte-stable no-op or the write bumps
/// `resourceVersion`, re-triggers the reconciler through its own primary
/// watch, and hot-loops. A naive "stamp `lastProbeAt: now` on every success"
/// would differ on every pass. So the fold fires only when:
///
/// * `probe_run` — a probe's own result; safe to stamp unconditionally because
///   the probe deletes its Job after finalizing (once-only), or
/// * `lastProbeAt` was never stamped — one-time seeding (see
///   [`SuccessFoldReason::Seed`]), or
/// * a failure streak / non-`True` `BackendReachable` needs healing (see
///   [`SuccessFoldReason::Heal`]).
///
/// In the steady state (strict re-read, seeded, healthy) it returns `None` and
/// the fold contributes NOTHING to the patch.
pub fn success_fold(
    probe_run: bool,
    health: Option<&RepositoryHealthStatus>,
    backend_reachable_true: bool,
    now: &str,
) -> Option<SuccessFold> {
    let reason = if probe_run {
        SuccessFoldReason::Probe
    } else if health.and_then(|h| h.last_probe_at.as_deref()).is_none() {
        SuccessFoldReason::Seed
    } else if health
        .and_then(|h| h.consecutive_probe_failures)
        .unwrap_or(0)
        > 0
        || health.and_then(|h| h.first_failure_at.as_deref()).is_some()
        || !backend_reachable_true
    {
        SuccessFoldReason::Heal
    } else {
        // Steady state: healthy, seeded, not a probe. Writing anything here
        // (even an identical value with a fresh timestamp) defeats the
        // byte-stable no-op the finalize arm depends on.
        return None;
    };
    Some(SuccessFold {
        reason,
        health_patch: probe_success_health_patch(now),
    })
}

/// Fold ONE backend failure into the unified sensor's `status.health` state:
/// streak = prior+1, `firstFailureAt` continues an active streak (fresh stamp
/// on a new episode), `lastProbeAt` = now — the anchor
/// [`strict_retry_holdoff`](super::strict_retry_holdoff) measures the relaunch backoff from. Extracted from
/// [`reconcile_probe_failure`] (which delegates) so the result-less recycle
/// route can arm the SAME holdoff (#415: that route previously wrote no
/// health at all, so the anchor went stale and the gate failed open into a
/// flat ~2.5-minute relaunch metronome).
///
/// Widening note: this stamps `lastProbeAt` on repositories no probe ever ran
/// against. That is safe for `health_probe_due`'s timer because `probe_action`
/// requires `phase_is_ready` and every writer here also writes a non-Ready
/// phase; and it is exactly what the holdoff needs (a per-failure anchor).
/// `probe_attempt_at` is `None` here — callers MUST patch through
/// [`probe_failure_health_patch`], which emits the explicit JSON null a typed
/// `None` cannot express through a merge patch.
pub fn failure_streak_health(
    prior: Option<&RepositoryHealthStatus>,
    now: &str,
) -> RepositoryHealthStatus {
    let prior_failures = prior
        .and_then(|h| h.consecutive_probe_failures)
        .unwrap_or(0)
        .max(0);
    let first_failure_at = prior
        .and_then(|h| {
            if prior_failures > 0 {
                h.first_failure_at.clone()
            } else {
                None
            }
        })
        .unwrap_or_else(|| now.to_string());
    RepositoryHealthStatus {
        last_probe_at: Some(now.to_string()),
        last_healthy_at: prior.and_then(|h| h.last_healthy_at.clone()),
        consecutive_probe_failures: Some(prior_failures + 1),
        first_failure_at: Some(first_failure_at),
        probe_attempt_at: None,
        last_failed_connect: None,
        last_early_connect_at: None,
    }
}

/// Fold a **failing** probe into the health state (via
/// [`failure_streak_health`]), applying the consecutive-failure debounce: the
/// loud `BackendReachable=False` condition (and its Warning event) is raised
/// only once `failure_threshold` consecutive failures have accrued, so a
/// single transient blip never alarms or nudges a destructive manual recreate.
///
/// **Phase is the caller's concern** and is mode-dependent since M4: the caller
/// feeds the post-fold streak into [`breaker_verdict`](super::breaker_verdict) — under `onFailure:
/// Alert` (or below the threshold) the phase stays `Ready` (alert-only, the
/// pre-#345 contract); under the default `Degrade` a threshold-crossing streak
/// opens the circuit breaker and the caller moves the phase to `Degraded`.
/// This fn also feeds the STRICT retry loop while the breaker is open (the
/// recycle-to-`Degraded` path in both `finalize_bootstrap` twins folds it), so
/// `consecutiveProbeFailures` keeps climbing across probe *and* strict connect
/// failures — one unified backend sensor.
///
/// The event fires on a *transition*: the first reconcile that crosses the
/// threshold, or one where the failure *reason* changes (e.g. `BackendUnreachable`
/// → `RepositoryVanished`), so an escalation is never silently swallowed.
pub fn reconcile_probe_failure(
    existing: &[Condition],
    prior: Option<&RepositoryHealthStatus>,
    kind: ProbeFailureKind,
    failure_threshold: i64,
    now: &str,
    generation: Option<i64>,
) -> ProbeUpdate {
    let health = failure_streak_health(prior, now);
    let consecutive = health.consecutive_probe_failures.unwrap_or(1);

    let threshold = kind.failure_threshold(failure_threshold).max(1);
    if consecutive < threshold {
        // Debounce window: not yet confident. Leave conditions untouched (the prior
        // BackendReachable state stands) and emit no event.
        return ProbeUpdate {
            conditions: existing.to_vec(),
            health,
            event: None,
        };
    }

    let (reason, action, message): (&'static str, &'static str, String) = match kind {
        ProbeFailureKind::Vanished => (
            REPOSITORY_VANISHED_REASON,
            VERIFY_BACKEND_ACTION,
            format!(
                "kopia repository is missing: the backend is reachable but the format blob is \
                 gone ({consecutive} consecutive failing probes). Data blobs may still remain, \
                 so kopiur will not re-create it. Fix: before re-creating it, confirm the \
                 backend is empty and no other Repository/ClusterRepository uses it."
            ),
        ),
        ProbeFailureKind::Unreachable => (
            BACKEND_UNREACHABLE_REASON,
            CHECK_BACKEND_ACTION,
            format!(
                "repository backend failed its health probe ({consecutive} consecutive failing \
                 probes): it is unreachable, a path or mount is missing, or credentials or the \
                 lock failed. This is not treated as a wipe. Fix: check the backend, \
                 credentials, and any mounted volume."
            ),
        ),
        ProbeFailureKind::TimedOut => (
            PROBE_DEADLINE_EXCEEDED_REASON,
            RAISE_BOOTSTRAP_DEADLINE_ACTION,
            format!(
                "backend health probe hit its activeDeadlineSeconds ({consecutive} consecutive \
                 deadline-killed probes). The backend may be reachable but slow (e.g. a cold \
                 cache over a large index); this is not an outage. Fix: raise \
                 spec.bootstrap.failurePolicy.activeDeadlineSeconds; maintenance keeps running \
                 and shortens connect time."
            ),
        ),
        ProbeFailureKind::LoginRefused | ProbeFailureKind::CertificateUntrusted => (
            breaker_reason(kind),
            breaker_action(kind),
            breaker_open_message(kind).to_string(),
        ),
    };

    // Fire on a transition: prior was not already `False` with this same reason.
    let prior_false_reason = existing
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .filter(|c| c.status == "False")
        .map(|c| c.reason.as_str());
    let event = (prior_false_reason != Some(reason)).then_some(ProbeWarning {
        reason,
        action,
        message: message.clone(),
    });
    let conditions = io::upsert_condition(
        existing,
        BACKEND_REACHABLE_CONDITION,
        false,
        reason,
        &message,
        generation,
    );
    ProbeUpdate {
        conditions,
        health,
        event,
    }
}
