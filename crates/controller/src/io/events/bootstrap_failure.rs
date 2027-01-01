//! [`BootstrapFailure`]: why a bootstrap did not yield a healthy repository,
//! its condition/Event projection, and its retry route ([`FailureRoute`]).

use super::*;

use k8s_openapi::api::core::v1::ObjectReference;

use kopiur_kopia::KopiaErrorClass;

use crate::consts::{
    BOOTSTRAP_JOB_FAILED_REASON, CHECK_BACKEND_ACTION, ENABLE_CREATE_ACTION,
    REPOSITORY_NOT_INITIALIZED_REASON,
};
use crate::context::Context;
use crate::health::server_refusal_message;

/// Why an object-store repository bootstrap Job did not yield a healthy
/// repository. Each variant maps **exhaustively** (ADR §5.5) to a
/// `Bootstrapped=False` condition reason/message and a Warning Event, so a new
/// terminal failure mode forces an explicit decision instead of silently
/// degrading. Shared by the `Repository` and `ClusterRepository` finalizers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapFailure {
    /// The mover ran and wrote a structured failure result: kopia could not
    /// connect to / create the repository. Carries the kopia error class and the
    /// human message (its stderr tail), exactly as the mover classified them.
    Backend {
        /// The kopia error class the mover recorded (drives the Event `reason`).
        class: KopiaErrorClass,
        /// The mover's persisted failure message (stable across re-reads).
        message: String,
    },
    /// The bootstrap Job reached a terminal/failed state but wrote **no** result:
    /// the mover pod crashed, was OOM-killed/evicted, or never scheduled (e.g. a
    /// missing mover ServiceAccount). The cause lives in the Job's pod logs.
    /// A deadline kill is its own [`JobDeadlineExceeded`](Self::JobDeadlineExceeded)
    /// variant (issue #414); this bucket covers it only as the no-reason fallback
    /// on a cluster whose Job `Failed` condition omits the reason string.
    JobFailedWithoutResult {
        /// The bootstrap Job's name, so the message can point an operator at it.
        job_name: String,
    },
    /// The bootstrap Job was killed by its `activeDeadlineSeconds` before the
    /// mover could write a result (issue #414): the Job's `Failed` condition
    /// carries `reason: DeadlineExceeded`. Distinct from
    /// [`JobFailedWithoutResult`](Self::JobFailedWithoutResult) because the
    /// remediation is the opposite of a backend hunt — the backend may be
    /// healthy but *slow* (a cold-cache `kopia repository connect` scales with
    /// index-blob count), so the fix is a longer deadline plus maintenance
    /// (index compaction), and kopiur retries with a progressively longer
    /// deadline itself.
    JobDeadlineExceeded {
        /// The bootstrap Job's name.
        job_name: String,
        /// The `activeDeadlineSeconds` the killed Job actually ran with (read
        /// off its spec — exact even under deadline escalation).
        deadline_secs: i64,
    },
    /// The mover connected and found **no** repository at the backend, but
    /// `spec.create.enabled` is `false`, so it declined to initialize one. Not a
    /// kopia backend error — a kopiur create-policy outcome — so it gets its own
    /// reason/message/action ("set spec.create.enabled: true") instead of a bare,
    /// confusing `NotFound`. Signalled by the mover via
    /// [`kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_CLASS`].
    RepositoryNotInitialized,
    /// The connect found **no** repository at the backend, `spec.create.enabled`
    /// was (usually) on, but this object has been `Ready` before — a pinned
    /// `status.uniqueId` — so kopiur refused to create a fresh empty repository
    /// over the wiped one (issue #435). Signalled by the mover via
    /// [`kopiur_mover::bootstrap::REPOSITORY_REINITIALIZE_BLOCKED_CLASS`], and
    /// produced identically by the in-process bare-path connect arm.
    ///
    /// Split from [`RepositoryNotInitialized`](Self::RepositoryNotInitialized)
    /// because the remediation is the opposite: not "enable create" (it already
    /// is), but "restore the backend, or acknowledge the wipe with
    /// `allow-reinitialize`". Conflating them is exactly the bug #435 reported.
    RepositoryReinitializeBlocked {
        /// The full, volatile-free hint —
        /// [`kopiur_mover::bootstrap::reinitialize_blocked_message`], which is
        /// the single producer of this text on both paths, leading with the
        /// `kubectl annotate` command so a 1024-byte Event note cannot eat it.
        message: String,
    },
    /// A `spec.seed` failed (issue #380). Its own variant rather than a
    /// [`Backend`](Self::Backend) one because the seed sentinels are kopiur
    /// seeding-policy outcomes, not kopia stderr classes — routed through
    /// [`KopiaErrorClass::from_label`] they would all collapse to `Unknown`,
    /// losing both the reason a user sees and the retry routing.
    Seed {
        /// Which seeding failure the mover reported.
        failure: SeedFailure,
        /// The mover's persisted, volatile-free message (a constant for three
        /// of the four; `SeedIncomplete` carries counts and a bounded sample,
        /// so it cannot be one).
        message: String,
    },
    /// **The mover-skew guard** (issue #380): the work spec armed a
    /// `spec.seed`, and the mover reported SUCCESS carrying no seed outcome.
    ///
    /// `BootstrapResult.seed` is mover-authored and every seed-armed success
    /// path emits one — the `AlreadyInitialized` no-op included — so its
    /// absence is proof the running image predates `spec.seed`: it dropped the
    /// unknown field, fell into the create fallback, and initialized an EMPTY
    /// repository. Accepting that success would report `Ready` over a
    /// repository with no history, which is the failure #380 exists to
    /// prevent. Terminal: only an image upgrade changes it.
    SeedMoverTooOld,
    /// The mover reported a broken internal invariant
    /// ([`kopiur_mover::bootstrap::BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS`]).
    /// Terminal by construction: the same inputs reproduce the same
    /// contradiction, so retrying would spin a Job forever while hiding the
    /// defect behind it.
    InternalInconsistency {
        /// The mover's message, naming the contradiction.
        message: String,
    },
}

impl BootstrapFailure {
    /// The machine-readable `reason` shared by the `Bootstrapped=False` condition
    /// and the Warning Event — they must match (ADR §5.5). A backend rejection
    /// reuses the kopia class label; a result-less Job failure is its own reason
    /// so the two are never conflated.
    pub fn reason(&self) -> &'static str {
        match self {
            BootstrapFailure::Backend { class, .. } => class.as_str(),
            BootstrapFailure::JobFailedWithoutResult { .. } => BOOTSTRAP_JOB_FAILED_REASON,
            BootstrapFailure::JobDeadlineExceeded { .. } => {
                crate::consts::BOOTSTRAP_DEADLINE_EXCEEDED_REASON
            }
            BootstrapFailure::RepositoryNotInitialized => REPOSITORY_NOT_INITIALIZED_REASON,
            BootstrapFailure::RepositoryReinitializeBlocked { .. } => {
                crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON
            }
            BootstrapFailure::Seed { failure, .. } => failure.reason(),
            BootstrapFailure::SeedMoverTooOld => kopiur_api::consts::SEED_MOVER_TOO_OLD_REASON,
            BootstrapFailure::InternalInconsistency { .. } => {
                kopiur_mover::bootstrap::BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS
            }
        }
    }

    /// Which seeding failure this is, or `None` when it is not one. Drives the
    /// `Seeded=False` condition the seed finalizers fold in beside
    /// `Bootstrapped=False` (issue #380) — the skew guard counts, because it
    /// too is a statement about the seed.
    pub fn seed_reason(&self) -> Option<&'static str> {
        match self {
            BootstrapFailure::Seed { failure, .. } => Some(failure.reason()),
            BootstrapFailure::SeedMoverTooOld => {
                Some(kopiur_api::consts::SEED_MOVER_TOO_OLD_REASON)
            }
            BootstrapFailure::Backend { .. }
            | BootstrapFailure::JobFailedWithoutResult { .. }
            | BootstrapFailure::JobDeadlineExceeded { .. }
            | BootstrapFailure::RepositoryNotInitialized
            | BootstrapFailure::RepositoryReinitializeBlocked { .. }
            | BootstrapFailure::InternalInconsistency { .. } => None,
        }
    }

    /// Whether this failure means "the backend answered but the kopia repository
    /// is absent" (an empty/uninitialized backend) rather than "the backend is
    /// unreachable / the connect otherwise failed". Only the
    /// [`RepositoryNotInitialized`](Self::RepositoryNotInitialized) and
    /// [`RepositoryReinitializeBlocked`](Self::RepositoryReinitializeBlocked)
    /// sentinels — which are emitted *only* for a genuine `repository not
    /// initialized`, never a missing path/mount — qualify. The health probe uses
    /// this to choose between `RepositoryVanished` and `BackendUnreachable`; it
    /// must stay exhaustive so a new failure variant can't silently default to
    /// "repository absent" (which could, in a future auto-recreate, be
    /// catastrophic).
    pub fn is_repository_absent(&self) -> bool {
        match self {
            BootstrapFailure::RepositoryNotInitialized => true,
            // #435: the SAME observation as its sibling — the backend answered and
            // holds no repository — differing only in why kopiur declined to make
            // one. It IS a vanished backend, and it is the one that matters most:
            // a once-Ready repository whose storage is gone.
            BootstrapFailure::RepositoryReinitializeBlocked { .. } => true,
            // A seed failure says something about the SOURCE or the copy, never
            // "this repository's backend is empty" — and the skew guard says the
            // opposite (an empty repository was just created here). Routing any
            // of them as "absent" would feed the probe's `RepositoryVanished`
            // path, whose remediation copy is about a WIPE.
            BootstrapFailure::Backend { .. }
            | BootstrapFailure::JobFailedWithoutResult { .. }
            | BootstrapFailure::JobDeadlineExceeded { .. }
            | BootstrapFailure::Seed { .. }
            | BootstrapFailure::SeedMoverTooOld
            | BootstrapFailure::InternalInconsistency { .. } => false,
        }
    }

    /// Whether this failure should RECYCLE the bootstrap Job and retry instead
    /// of parking the repository at terminal `Failed`.
    ///
    /// A result-less Job failure carries **no backend verdict** — the mover
    /// crashed, was evicted, blew its deadline, or (the apiserver-outage
    /// incident) could not write its result ConfigMap because the control
    /// plane was down. Terminal `Failed` is reserved for non-retryable
    /// *verdicts*; infrastructure eating the Job is retryable, and without the
    /// recycle the reconciler re-reads the same dead Job every pass until its
    /// TTL reaps it (minutes-to-hours of self-heal latency after an outage).
    /// Typed backend rejections and the create-disabled sentinel keep the
    /// terminal park: retrying them cannot succeed without a spec change.
    /// Exhaustive so a new variant must choose.
    /// A seed failure recycles too, and the reason is worth stating: all four
    /// seed sentinels describe a world that can change — a source that will
    /// exist or fill up later, a copy the next attempt finishes — and the
    /// bootstrap is the only thing that can act on the change. The last two
    /// (`SeedIncomplete`, `SeedLeftEmpty`) are retryable **only because the
    /// relaunch resumes** (`SeedOpSpec::resume`, driven by the durable
    /// seed-attempt marker `status.seed.startedAt`): without that the relaunch
    /// would connect to the half-seeded repository, report the
    /// `AlreadyInitialized` no-op, and go `Ready` carrying exactly the history
    /// the failure just refused. The two are joined at the hip — if the marker
    /// or the resume plumbing is ever removed, these must go terminal with it.
    ///
    /// The skew guard and the internal-inconsistency class stay terminal: an
    /// old mover image and a broken mover invariant both reproduce identically
    /// on every attempt, so retrying hides them behind a two-minute loop.
    pub fn recycles_for_retry(&self) -> bool {
        match self {
            BootstrapFailure::JobFailedWithoutResult { .. }
            // A deadline kill is infrastructure eating the Job before a verdict
            // existed — retryable by the same reasoning, and the retry gets a
            // progressively longer deadline (issue #414).
            | BootstrapFailure::JobDeadlineExceeded { .. }
            | BootstrapFailure::Seed { .. } => true,
            BootstrapFailure::Backend { .. }
            | BootstrapFailure::RepositoryNotInitialized
            // #435 is terminal for a human in exactly the way its sibling is:
            // retrying re-observes the same empty backend. The way out is an ack
            // or a restored backend, and both re-trigger the reconciler.
            | BootstrapFailure::RepositoryReinitializeBlocked { .. }
            | BootstrapFailure::SeedMoverTooOld
            | BootstrapFailure::InternalInconsistency { .. } => false,
        }
    }

    /// Whether this failed strict-bootstrap verdict should recycle-and-retry as
    /// `Degraded` feeding the unified backend sensor, instead of parking
    /// terminal `Failed` — a backend verdict of class `RepositoryUnavailable`,
    /// or a Job-deadline kill (#414), on a repository that has bootstrapped
    /// before (`status.uniqueId` pinned). This is the strict-verdict half of the
    /// #345 circuit breaker: without it, a breaker-opened `Degraded` repository
    /// is overwritten to terminal `Failed` one pass later by its own strict
    /// retry's `Backend` verdict.
    ///
    /// Deliberately NOT `class.is_retryable()`: `Locked` (a stale kopia lock)
    /// and `SourceError` are not outages — they previously parked visibly at
    /// `Failed`/Stalled with an actionable condition, and looping them
    /// `Degraded` forever would hide them (audit 3c). A never-bootstrapped repo
    /// (`bootstrapped == false`) keeps fail-fast terminal `Failed` so a
    /// first-bootstrap misconfiguration still fails loudly for GitOps. The
    /// `RepositoryNotInitialized` sentinel never recycles either: while
    /// `Degraded` the strict retry runs with auto-create forbidden, so that
    /// verdict is how a *real* wipe escalates out of the retry loop to a
    /// visible terminal `Failed` (see `health::breaker_verdict`). Exhaustive
    /// over both the variants and `KopiaErrorClass` — no `_ =>` — so a new
    /// class/variant must choose.
    pub fn retryable_outage_for_bootstrapped(&self, bootstrapped: bool) -> bool {
        match self {
            BootstrapFailure::Backend { class, .. } => {
                bootstrapped
                    && match class {
                        KopiaErrorClass::RepositoryUnavailable => true,
                        KopiaErrorClass::AuthFailure
                        | KopiaErrorClass::AccessDenied
                        | KopiaErrorClass::PermissionDenied
                        | KopiaErrorClass::NotFound
                        | KopiaErrorClass::Locked
                        | KopiaErrorClass::SourceError
                        // All three need a change to the login, the server or the spec.
                        | KopiaErrorClass::ServerAccessDenied
                        | KopiaErrorClass::ServerCertificateUntrusted
                        | KopiaErrorClass::UnsupportedOnServer
                        | KopiaErrorClass::Unknown => false,
                    }
            }
            // A deadline kill on a BOOTSTRAPPED repo joins the outage sensor
            // (#414): `recycle_bootstrap_outage` folds it as
            // `ProbeFailureKind::TimedOut`, so the streak/backoff/breaker
            // machinery — and the deadline escalation keyed on the streak —
            // see deadline kills. A never-bootstrapped repo keeps the plain
            // recycle route (there is no sensor state to feed yet; the #415
            // streak stamp there still arms the holdoff).
            BootstrapFailure::JobDeadlineExceeded { .. } => bootstrapped,
            BootstrapFailure::JobFailedWithoutResult { .. }
            | BootstrapFailure::RepositoryNotInitialized
            // #435: the escalation OUT of the retry loop, exactly like its
            // sibling. While `Degraded` the strict retry runs with create
            // forbidden, so this verdict is how a real wipe of a once-Ready
            // repository stops looping and parks visibly at terminal `Failed`
            // with the annotate command in its condition.
            | BootstrapFailure::RepositoryReinitializeBlocked { .. }
            // A seed failure only ever fires on a repository that has NEVER
            // bootstrapped (the seed is armed only while `status.uniqueId` is
            // unset), so this arm is unreachable for it — and it already has
            // its own recycle route, which must not be shadowed by the outage
            // sensor's streak/breaker bookkeeping.
            | BootstrapFailure::Seed { .. }
            | BootstrapFailure::SeedMoverTooOld
            | BootstrapFailure::InternalInconsistency { .. } => false,
        }
    }

    /// Which retry route a failed bootstrap takes. The single, tested place
    /// route precedence lives (issue #415): the outage sensor is checked FIRST,
    /// so a variant that both recycles and feeds the sensor can never be
    /// silently shadowed into the sensor-less recycle arm; the seed carve-out
    /// keeps its documented flat, prompt DR retry cadence
    /// (`docs/src/content/docs/scenarios/dr-with-replicated-repository.mdx`) out of the
    /// exponential backoff.
    pub fn route(&self, bootstrapped: bool) -> FailureRoute {
        if self.retryable_outage_for_bootstrapped(bootstrapped) {
            FailureRoute::OutageSensor
        } else if matches!(self, BootstrapFailure::Seed { .. }) {
            FailureRoute::SeedRetry
        } else if self.recycles_for_retry() {
            FailureRoute::Recycle
        } else {
            FailureRoute::Terminal
        }
    }

    /// The stable, actionable condition message (what failed / why / how to find
    /// the cause). Volatile-free so the guarded status write stays a no-op across
    /// repeated identical failures (no hot-loop — see [`crate::io::patch_status_if_changed`]).
    ///
    /// What kopia prints when a server refuses it does not say what to do, so that gets the
    /// words a failed probe has. kopia's own go into the Event.
    pub fn condition_message(&self) -> String {
        match self {
            BootstrapFailure::Backend { class, message } => {
                server_refusal_message(*class).map_or_else(|| message.clone(), str::to_string)
            }
            BootstrapFailure::JobFailedWithoutResult { job_name } => {
                bootstrap_job_failed_message(job_name)
            }
            BootstrapFailure::JobDeadlineExceeded {
                job_name,
                deadline_secs,
            } => bootstrap_deadline_exceeded_message(job_name, *deadline_secs),
            BootstrapFailure::RepositoryNotInitialized => {
                kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_MESSAGE.to_string()
            }
            BootstrapFailure::RepositoryReinitializeBlocked { message } => message.clone(),
            BootstrapFailure::Seed { message, .. }
            | BootstrapFailure::InternalInconsistency { message } => message.clone(),
            BootstrapFailure::SeedMoverTooOld => seed_mover_too_old_message(),
        }
    }

    /// What kopia printed when a server refused it, without the command line. `None` for
    /// any other failure. For Events: [`Self::condition_message`] only says what to do,
    /// and the fingerprints kopia compared are nowhere else.
    pub fn refusal_detail(&self) -> Option<String> {
        let BootstrapFailure::Backend { class, message } = self else {
            return None;
        };
        server_refusal_message(*class)?;
        let detail = truncate_for_note(kopia_detail(message), EVENT_MESSAGE_BUDGET_BYTES);
        Some(detail)
    }

    /// Publish this failure as a Warning Event on `regarding`. The `Backend`
    /// variant reuses the kopia-class remediation machinery
    /// (`backend_failure_event`); the result-less variant carries its own
    /// actionable note. Both are clamped to `EVENT_NOTE_MAX_BYTES`.
    pub async fn publish(&self, ctx: &Context, regarding: &ObjectReference, name: &str) {
        match self {
            BootstrapFailure::Backend { class, message } => {
                publish_backend_failure(ctx, regarding, name, *class, message).await;
            }
            BootstrapFailure::JobFailedWithoutResult { job_name } => {
                let note = truncate_for_note(
                    &bootstrap_job_failed_message(job_name),
                    EVENT_NOTE_MAX_BYTES,
                );
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    BOOTSTRAP_JOB_FAILED_REASON,
                    CHECK_BACKEND_ACTION,
                    note,
                )
                .await;
            }
            BootstrapFailure::JobDeadlineExceeded {
                job_name,
                deadline_secs,
            } => {
                let note = truncate_for_note(
                    &bootstrap_deadline_exceeded_message(job_name, *deadline_secs),
                    EVENT_NOTE_MAX_BYTES,
                );
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    crate::consts::BOOTSTRAP_DEADLINE_EXCEEDED_REASON,
                    crate::consts::RAISE_BOOTSTRAP_DEADLINE_ACTION,
                    note,
                )
                .await;
            }
            BootstrapFailure::RepositoryNotInitialized => {
                let note = truncate_for_note(
                    kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_MESSAGE,
                    EVENT_NOTE_MAX_BYTES,
                );
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    REPOSITORY_NOT_INITIALIZED_REASON,
                    ENABLE_CREATE_ACTION,
                    note,
                )
                .await;
            }
            BootstrapFailure::RepositoryReinitializeBlocked { message } => {
                // The message leads with the `kubectl annotate` command precisely
                // so this truncation cannot remove it.
                let note = truncate_for_note(message, EVENT_NOTE_MAX_BYTES);
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON,
                    crate::consts::ACKNOWLEDGE_REINITIALIZE_ACTION,
                    note,
                )
                .await;
            }
            BootstrapFailure::Seed { failure, message } => {
                let note = truncate_for_note(message, EVENT_NOTE_MAX_BYTES);
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    failure.reason(),
                    failure.action(),
                    note,
                )
                .await;
            }
            BootstrapFailure::SeedMoverTooOld => {
                let note = truncate_for_note(&seed_mover_too_old_message(), EVENT_NOTE_MAX_BYTES);
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    kopiur_api::consts::SEED_MOVER_TOO_OLD_REASON,
                    crate::consts::UPGRADE_MOVER_IMAGE_ACTION,
                    note,
                )
                .await;
            }
            BootstrapFailure::InternalInconsistency { message } => {
                let note = truncate_for_note(message, EVENT_NOTE_MAX_BYTES);
                publish_warning(
                    ctx,
                    regarding,
                    name,
                    kopiur_mover::bootstrap::BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS,
                    crate::consts::REPORT_KOPIUR_BUG_ACTION,
                    note,
                )
                .await;
            }
        }
    }
}

/// Which retry route a failed bootstrap takes ([`BootstrapFailure::route`]).
/// A closed enum so the `Repository`/`ClusterRepository` finalizers `match` it
/// exhaustively — route precedence is decided (and unit-tested) in exactly one
/// place instead of two hand-copied `if` chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureRoute {
    /// A retryable backend verdict (or deadline kill) on a once-bootstrapped
    /// repository: recycle and retry as `Degraded`, feeding the unified backend
    /// sensor (streak, breaker, exponential backoff) — the #345 M4 path.
    OutageSensor,
    /// A result-less infrastructure failure: recycle the dead Job and retry as
    /// `Degraded` with the failure streak stamped so the strict-retry holdoff
    /// backs off exponentially (issue #415).
    Recycle,
    /// A `spec.seed` failure: recycle and retry PROMPTLY (flat cadence, no
    /// streak) — the documented DR contract keeps seed retries at roughly two
    /// minutes because this is the flow you are in on the worst day of the
    /// year (`docs/src/content/docs/scenarios/dr-with-replicated-repository.mdx`).
    SeedRetry,
    /// A non-retryable verdict: park terminal `Failed` (kstatus-Stalled).
    Terminal,
}
