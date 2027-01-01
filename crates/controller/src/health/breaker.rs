//! The repository circuit breaker: phase verdicts, strict-retry backoff, the
//! timeout-streak deadline escalation, and the maintenance exemption.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::parse_rfc3339_utc;

use kopiur_api::RepositoryPhase;
use kopiur_api::repository::ProbeOnFailure;
use kopiur_kopia::KopiaErrorClass;

use crate::consts::{
    BACKEND_REACHABLE_CONDITION, BACKEND_UNREACHABLE_REASON, BOOTSTRAP_DEADLINE_EXCEEDED_REASON,
    CHECK_BACKEND_ACTION, CHECK_CREDENTIALS_ACTION, PROBE_DEADLINE_EXCEEDED_REASON,
    RAISE_BOOTSTRAP_DEADLINE_ACTION, REPOSITORY_BOOTSTRAPPED_CONDITION, REPOSITORY_VANISHED_REASON,
    VERIFY_BACKEND_ACTION,
};

use super::ProbeFailureKind;

// ---------------------------------------------------------------------------
// The repository circuit breaker (#345 M4).
//
// The probe (and the strict retry loop) is the sensor; `breaker_verdict` is the
// switch. Open = phase `Degraded`, which the backup/replication consumer gates
// read as "paused". Maintenance is deliberately EXEMPT since #413
// (`maintenance_may_proceed`): it keeps running unless the backend is
// confirmed unreachable/vanished, because index compaction is often the cure.
// Closed again by any successful strict connect via `success_fold`'s Heal case.
// ---------------------------------------------------------------------------

/// What a threshold-crossing check decides for the repository phase. A closed
/// two-state enum so both reconcilers `match` exhaustively (CLAUDE.md
/// "type-safety end-to-end") and a future variant cannot compile unhandled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerVerdict {
    /// Keep the phase `Ready`: the streak is below the threshold, or the spec
    /// chose `onFailure: Alert` (alert-only, the pre-#345 contract).
    StayReady,
    /// Open the circuit breaker: move the phase to `Degraded`, pausing backups,
    /// maintenance, and replication until a connect succeeds (recovery is
    /// automatic via the strict retry loop + `success_fold`).
    Open,
}

/// Decide whether a failing backend sensor opens the circuit breaker: `Open`
/// iff `consecutive >= threshold` (clamped to at least 1, mirroring
/// [`reconcile_probe_failure`](super::reconcile_probe_failure)) AND the effective policy is
/// [`ProbeOnFailure::Degrade`]. Exhaustive over [`ProbeOnFailure`].
///
/// Deliberately does NOT take a [`ProbeFailureKind`]: BOTH kinds open the
/// breaker. `Unreachable` is the obvious outage; a `Vanished` verdict (backend
/// reachable, kopia format blob absent) ALSO makes every backup doomed, so
/// pausing is equally right — and the breaker's own strict re-check escalates a
/// *real* wipe to terminal `Failed` anyway: while `Degraded`, the strict retry
/// bootstrap runs with auto-create forbidden (pinned `uniqueId`, see
/// [`effective_create`](super::effective_create)), so a truly absent repository comes back as the
/// `RepositoryNotInitialized` verdict, which
/// [`BootstrapFailure::retryable_outage_for_bootstrapped`](crate::io::BootstrapFailure::retryable_outage_for_bootstrapped)
/// refuses to recycle — parking the repository visibly at `Failed` instead of
/// looping `Degraded` forever over a backend that needs a human.
pub fn breaker_verdict(
    consecutive: i64,
    threshold: i64,
    on_failure: ProbeOnFailure,
) -> BreakerVerdict {
    match on_failure {
        ProbeOnFailure::Alert => BreakerVerdict::StayReady,
        ProbeOnFailure::Degrade => {
            if consecutive >= threshold.max(1) {
                BreakerVerdict::Open
            } else {
                BreakerVerdict::StayReady
            }
        }
    }
}

/// The machine `reason` carried by the kstatus `Ready` condition (and the
/// breaker-trip Warning event) while the breaker is open — reuses the
/// `BackendReachable` reason vocabulary so status and event agree on the cause.
pub fn breaker_reason(kind: ProbeFailureKind) -> &'static str {
    match kind {
        ProbeFailureKind::Vanished => REPOSITORY_VANISHED_REASON,
        ProbeFailureKind::Unreachable => BACKEND_UNREACHABLE_REASON,
        ProbeFailureKind::TimedOut => PROBE_DEADLINE_EXCEEDED_REASON,
        ProbeFailureKind::LoginRefused => KopiaErrorClass::ServerAccessDenied.as_str(),
        ProbeFailureKind::CertificateUntrusted => {
            KopiaErrorClass::ServerCertificateUntrusted.as_str()
        }
    }
}

/// The remediation `action` for the breaker-trip Warning event, matching the
/// probe alert's own kind→action mapping.
pub fn breaker_action(kind: ProbeFailureKind) -> &'static str {
    match kind {
        ProbeFailureKind::Vanished => VERIFY_BACKEND_ACTION,
        ProbeFailureKind::Unreachable => CHECK_BACKEND_ACTION,
        ProbeFailureKind::TimedOut => RAISE_BOOTSTRAP_DEADLINE_ACTION,
        ProbeFailureKind::LoginRefused => CHECK_CREDENTIALS_ACTION,
        ProbeFailureKind::CertificateUntrusted => CHECK_BACKEND_ACTION,
    }
}

/// The BYTE-STABLE condition message written while the breaker is open: names
/// what is paused and that recovery is automatic, with no volatile detail (the
/// stderr tail rides the Warning event only), so the guarded status write is a
/// true no-op across repeated identical failures.
pub fn breaker_open_message(kind: ProbeFailureKind) -> &'static str {
    match kind {
        ProbeFailureKind::Vanished => {
            "the backend is reachable but the kopia repository is missing. Backups, maintenance, \
             and replication are paused until a connect succeeds; retrying with backoff \
             (kopiur never auto-recreates)"
        }
        ProbeFailureKind::Unreachable => {
            "the repository backend is unreachable. Backups, maintenance, and replication are \
             paused until a connect succeeds; retrying with backoff"
        }
        ProbeFailureKind::TimedOut => {
            "the repository connect keeps exceeding its bootstrap deadline. Backups and \
             replication are paused until a connect succeeds; maintenance still runs; retrying \
             with backoff and a longer deadline. Fix: if the backend is just slow, raise \
             spec.bootstrap.failurePolicy.activeDeadlineSeconds"
        }
        ProbeFailureKind::LoginRefused => {
            "the kopia server refused the login: the password is wrong or the user does not \
             exist. Backups are paused until a connect succeeds. Fix: check \
             spec.backend.kopiaServer.login and its password Secret against the account on the \
             server; a changed Secret is tried at once"
        }
        ProbeFailureKind::CertificateUntrusted => {
            "the kopia server presents a certificate that spec.backend.kopiaServer.trust does \
             not accept. Backups are paused until a connect succeeds. Fix: if you changed the \
             certificate, update the fingerprint or the CA bundle; if not, find out who did"
        }
    }
}

/// [`breaker_open_message`] for a connect that a kopia server refused, or `None` for any
/// other failure. Whatever kind of connect it was, the fix is the same.
pub fn server_refusal_message(class: KopiaErrorClass) -> Option<&'static str> {
    match class {
        KopiaErrorClass::ServerAccessDenied => {
            Some(breaker_open_message(ProbeFailureKind::LoginRefused))
        }
        KopiaErrorClass::ServerCertificateUntrusted => {
            Some(breaker_open_message(ProbeFailureKind::CertificateUntrusted))
        }
        KopiaErrorClass::RepositoryUnavailable
        | KopiaErrorClass::AuthFailure
        | KopiaErrorClass::AccessDenied
        | KopiaErrorClass::PermissionDenied
        | KopiaErrorClass::NotFound
        | KopiaErrorClass::Locked
        | KopiaErrorClass::SourceError
        | KopiaErrorClass::UnsupportedOnServer
        | KopiaErrorClass::Unknown => None,
    }
}

/// Everything a probe-failure finalize writes that depends on the breaker
/// verdict — computed purely (and unit-tested once for both repository kinds)
/// so the finalize IO fns stay thin callers, the house pattern.
pub struct ProbeFailurePhase {
    /// Whether this verdict OPENS the breaker: drives the trip event/metric
    /// (fired on the transition only) and the short requeue into the strict
    /// retry loop.
    pub opened: bool,
    /// The typed phase, for [`crate::io::ready_outcome_for_phase`].
    pub phase: RepositoryPhase,
    /// The phase as written into the status merge patch.
    pub phase_str: &'static str,
    /// The kstatus `Ready` condition reason.
    pub ready_reason: &'static str,
    /// The kstatus `Ready` condition message — byte-stable (volatile detail
    /// rides the Event only), so the guarded status write stays a no-op across
    /// repeated identical failures.
    pub ready_message: &'static str,
    /// The requeue after finalizing: the caller's steady probe cadence while
    /// the phase stays `Ready`, or a short hop into the strict retry loop
    /// (whose cadence [`strict_retry_holdoff`] then governs) once opened.
    pub requeue: std::time::Duration,
}

/// Map a [`BreakerVerdict`] + [`ProbeFailureKind`] to the phase/conditions/
/// requeue a probe-failure finalize writes. `StayReady` keeps writing
/// `phase: Ready` explicitly — so under `onFailure: Alert` (or below the
/// threshold) a stray `Initializing`/`Degraded` from an earlier path still
/// self-heals, the pre-#345 contract. `Open` writes `Degraded` with the
/// byte-stable breaker message; it must NOT self-heal back — only a successful
/// connect closes the breaker (via [`success_fold`](super::success_fold)).
pub fn probe_failure_phase(
    verdict: BreakerVerdict,
    kind: ProbeFailureKind,
    steady_requeue: std::time::Duration,
) -> ProbeFailurePhase {
    match verdict {
        BreakerVerdict::StayReady => ProbeFailurePhase {
            opened: false,
            phase: RepositoryPhase::Ready,
            phase_str: "Ready",
            ready_reason: "Bootstrapped",
            ready_message: "repository connected; a health probe is failing (see \
                            BackendReachable), backups continue",
            requeue: steady_requeue,
        },
        BreakerVerdict::Open => ProbeFailurePhase {
            opened: true,
            phase: RepositoryPhase::Degraded,
            phase_str: "Degraded",
            ready_reason: breaker_reason(kind),
            ready_message: breaker_open_message(kind),
            requeue: std::time::Duration::from_secs(5),
        },
    }
}

/// The `status.phase` a bootstrap-Job LAUNCH (or a running-Job poll) writes for
/// a repository that is not yet `Ready`.
///
/// A `Degraded` repository keeps `Degraded` while its strict retry Job runs:
/// the breaker retries on a cycle, and flapping `Degraded`↔`Initializing` every
/// cycle would break any phase-keyed alert or gauge (audit 3d) — and briefly
/// misreport a paused repository as making first-bootstrap progress. Every
/// other pre-`Ready` state (first bootstrap, a spec-change re-bootstrap of a
/// `Ready`/`Failed` repo, a never-reconciled `Pending`) shows `Initializing` as
/// before. Exhaustive over [`RepositoryPhase`] — no `_ =>` — so a new phase
/// must choose.
pub fn launch_phase(prior: Option<&RepositoryPhase>) -> &'static str {
    match prior {
        Some(RepositoryPhase::Degraded) => "Degraded",
        Some(
            RepositoryPhase::Pending
            | RepositoryPhase::Initializing
            | RepositoryPhase::Ready
            | RepositoryPhase::Failed,
        )
        | None => "Initializing",
        // A phase this build cannot interpret is not a known-paused `Degraded`
        // repository, so the launch reports plain first-bootstrap progress
        // rather than inventing a breaker state it cannot verify.
        Some(RepositoryPhase::Unknown(_)) => "Initializing",
    }
}

/// The single cap on the strict-retry relaunch backoff (and, through
/// [`strict_retry_holdoff`], the launch gate), shared so the finalize requeue
/// and the gate can never disagree. 1800s (#415, matching the default probe
/// interval): against a paid-per-request object store every relaunch is a
/// cold-cache `kopia repository connect` billed per attempt, so a doomed loop
/// must decay to ~2 attempts/hour — while a healed backend is still noticed
/// within 30 minutes worst case.
pub const STRICT_RETRY_BACKOFF_CAP_SECS: u64 = 1800;

/// Requeue for the strict recycle-retry loop while the backend is unavailable:
/// exponential from 120s, doubling per consecutive failure, capped at
/// [`STRICT_RETRY_BACKOFF_CAP_SECS`] — `(120, 240, 480, 960, 1800, 1800, …)`
/// for inputs `0, 1, 2, 3, 4, …` (negative/zero input → 120s). Bounds
/// multi-day-outage Job churn (~48 Jobs/day worst case instead of 720) while
/// keeping worst-case recovery detection ≤ 30m. The caller passes the number
/// of failures *before* the retry being scheduled (post-fold streak minus
/// one), so the first retry after a fresh failure waits the base 120s.
pub fn strict_retry_backoff(consecutive_failures: i64) -> std::time::Duration {
    const BASE_SECS: u64 = 120;
    // 120 << 4 = 1920 already exceeds the cap, so clamping the exponent at 4
    // keeps the shift small and overflow-free for any i64 input (and any
    // future cap value only needs a clamp bump the test derives).
    let exponent = consecutive_failures.clamp(0, 4) as u32;
    std::time::Duration::from_secs((BASE_SECS << exponent).min(STRICT_RETRY_BACKOFF_CAP_SECS))
}

/// How long a `Degraded` repository must still WAIT before relaunching its
/// strict retry bootstrap Job: `Some(remaining)` to hold (requeue that long),
/// `None` to launch now.
///
/// This launch-side gate is what makes [`strict_retry_backoff`] real. The
/// finalize path's backoff *requeue* alone cannot bound Job churn: the status
/// patch that records the failure (streak++) re-triggers the reconciler through
/// its own primary watch immediately, and `bootstrap_create_due` is
/// unconditionally true for any non-`Ready` phase — so without this gate every
/// retry cycle relaunches the Job the moment the previous one is finalized,
/// regardless of the requeue. Same launch-stamp discipline as
/// [`crate::catalog::scan_requested_due`], keyed on `status.health.lastProbeAt`
/// (which [`failure_streak_health`](super::failure_streak_health) stamps on every failure fold — probe,
/// strict, or the result-less recycle route since #415).
///
/// **Fails OPEN** on every edge: not `Degraded`, no recorded failure streak, an
/// absent or unparseable stamp, or an elapsed backoff all mean "launch now" —
/// a malformed value can never wedge the retry loop (this controller is the
/// only writer of the field). A spec change bypasses the gate at the call site
/// (the user changed config and expects an immediate retry).
pub fn strict_retry_holdoff(
    phase_is_degraded: bool,
    consecutive_failures: i64,
    last_failure_at: Option<&str>,
    now: DateTime<Utc>,
) -> Option<std::time::Duration> {
    if !phase_is_degraded || consecutive_failures <= 0 {
        return None;
    }
    let last = parse_rfc3339_utc(last_failure_at?)?;
    let backoff = strict_retry_backoff(consecutive_failures - 1);
    let backoff_chrono = chrono::Duration::from_std(backoff).ok()?;
    let due = last + backoff_chrono;
    if due <= now {
        None
    } else {
        Some((due - now).to_std().unwrap_or(backoff))
    }
}

/// The consecutive-failure streak attributable to Job-DEADLINE kills, derived
/// from status alone: `consecutive_failures` iff the current `Bootstrapped` or
/// `BackendReachable` `False` condition carries a deadline reason
/// (`BootstrapDeadlineExceeded` / `ProbeDeadlineExceeded`), else `0` — a
/// crash-loop or outage streak must never inflate the deadline.
///
/// Threshold nuance (documented, not a bug): on a bootstrapped repository with
/// the default `failureThreshold: 3`, below-threshold probe failures leave
/// conditions untouched (the debounce), so escalation only engages once the
/// threshold crosses and the deadline reason lands on a condition. The
/// never-bootstrapped recycle route writes its `Bootstrapped=False` reason on
/// failure 1, so there escalation starts from attempt 2.
pub fn timeout_streak(conditions: &[Condition], consecutive_failures: i64) -> i64 {
    let deadline_reasoned = conditions.iter().any(|c| {
        (c.type_ == REPOSITORY_BOOTSTRAPPED_CONDITION || c.type_ == BACKEND_REACHABLE_CONDITION)
            && c.status == "False"
            && (c.reason == BOOTSTRAP_DEADLINE_EXCEEDED_REASON
                || c.reason == PROBE_DEADLINE_EXCEEDED_REASON)
    });
    if deadline_reasoned {
        consecutive_failures.max(0)
    } else {
        0
    }
}

/// The effective bootstrap-Job `activeDeadlineSeconds` under DEADLINE
/// ESCALATION (#414): `base << min(timeout_streak, 4)`, capped at
/// `max(base, STRICT_RETRY_BACKOFF_CAP_SECS)` — the operator applies the
/// "raise activeDeadlineSeconds until one connect succeeds" remediation
/// itself, in lockstep with the relaunch backoff (deadline ladder
/// 120→240→480→960→1800 at the default base), so a slow-but-alive backend
/// self-heals: one longer-deadline connect succeeds, maintenance (exempt from
/// the breaker for deadline degradation) compacts the index, the streak
/// resets, and the deadline returns to base. If even the 1800s rung fails, the
/// backend is genuinely dark and the honest breaker state stands.
///
/// Never reduces: the cap includes `base`, so an explicit user override larger
/// than the escalation cap is respected verbatim. `streak <= 0` → `base`.
///
/// Callers MUST feed the same status-derived value into
/// [`probe_attempt_timeout`](super::probe_attempt_timeout) as into the Job's limits — both are computed
/// before the Job is fetched, and the streak only grows between a launch and
/// its poll, so the computed attempt window only ever WIDENS relative to the
/// running Job's real deadline. An attempt window narrower than the Job's
/// deadline would recycle a live Job mid-connect (the #273 class).
pub fn escalated_bootstrap_deadline(base_secs: i64, timeout_streak: i64) -> i64 {
    let exponent = timeout_streak.clamp(0, 4) as u32;
    let cap = (STRICT_RETRY_BACKOFF_CAP_SECS as i64).max(base_secs);
    base_secs.saturating_mul(1_i64 << exponent).min(cap)
}

/// Whether the repository's backend is CONFIRMED down or wiped: a
/// `BackendReachable=False` condition whose reason is `BackendUnreachable`
/// (the probe's connect verdict says the backend is not answering) or
/// `RepositoryVanished` (the backend answers but the kopia repository is
/// gone). A deny-list on purpose: a deadline-killed probe
/// (`ProbeDeadlineExceeded`, #414) says "connect slower than the Job
/// deadline", which is NOT confirmation of an outage — and any future reason
/// passes through as not-confirmed by construction, so the maintenance gate
/// can never silently widen its own deny-list.
pub fn backend_confirmed_down(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .is_some_and(|c| {
            c.status == "False"
                && (c.reason == BACKEND_UNREACHABLE_REASON
                    || c.reason == REPOSITORY_VANISHED_REASON)
        })
}

/// Whether a `Maintenance` may spawn its mover Job against this repository —
/// the G7 gate's predicate (issue #413).
///
/// Keyed on **bootstrapped-before**
/// ([`AnyRepository::bootstrapped`](kopiur_api::repository::AnyRepository::bootstrapped)), NOT on
/// `phase == Ready`: an already-bootstrapped repository that went `Degraded`
/// *because* its index blobs need compacting (the probe deadline-kill spiral)
/// must still receive maintenance — maintenance IS the cure, and the
/// maintenance Job's own deadline is the 48h mover default, not the probe's
/// 120s. Deferring is reserved for the states where a maintenance pod is
/// doomed or dangerous:
///
/// - never bootstrapped (`Pending`/`Initializing`, or not `bootstrapped`) — there
///   is nothing to maintain yet, spawning just produces a doomed pod;
/// - `Degraded` with the backend CONFIRMED unreachable or the repository
///   vanished ([`backend_confirmed_down`]) — the #345 breaker semantics;
/// - terminal `Failed` — the verdict (bad credentials, locked, …) dooms a
///   maintenance connect identically;
/// - `Unknown` — a newer controller's phase; consumers must hold, not proceed.
///
/// A `Degraded` repo whose mover merely crash-loops (`BootstrapJobFailed`,
/// OOM, bad image — no `BackendReachable=False` written) still gets
/// maintenance: the Jobs are bounded (deterministic per-slot names +
/// single-flight) and may well succeed. Exhaustive over [`RepositoryPhase`].
pub fn maintenance_may_proceed(
    phase: Option<&RepositoryPhase>,
    bootstrapped: bool,
    conditions: &[Condition],
) -> bool {
    match phase {
        Some(RepositoryPhase::Ready) => true,
        Some(RepositoryPhase::Degraded) => bootstrapped && !backend_confirmed_down(conditions),
        Some(RepositoryPhase::Pending)
        | Some(RepositoryPhase::Initializing)
        | Some(RepositoryPhase::Failed)
        | Some(RepositoryPhase::Unknown(_))
        | None => false,
    }
}
