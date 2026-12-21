//! Controller error type and the kind-aware `error_policy` (ADR §5.2).
//!
//! Errors are classified [`ErrorClass::Transient`] (kopia subprocess, API
//! server, webhook outage — short retry) or [`ErrorClass::Structural`] (a bug
//! in the CRD/our logic — long retry, clamped at 5 min). The generic
//! [`error_policy_for`] logs, increments `controller_reconcile_errors_total`, and
//! requeues accordingly. Each per-CRD controller wires it via a tiny closure
//! that supplies the `kind` label.

use std::time::Duration;

use kube::runtime::controller::Action;

use crate::context::Context;

/// Backoff for transient errors (kopia / API server / webhook). ADR §5.2.
pub const TRANSIENT_BACKOFF: Duration = Duration::from_secs(30);
/// Maximum backoff for structural errors, clamped per ADR §5.2.
pub const STRUCTURAL_BACKOFF: Duration = Duration::from_secs(300);
/// Heartbeat interval for *terminal* errors — a permanent failure (e.g. filesystem
/// `PermissionDenied`, wrong repository password) that will not succeed on retry
/// without a spec change. We do NOT use a pure [`Action::await_change`] because the
/// kube maintainers warn it can miss updates on a watch desync; instead we requeue
/// on a long, deliberately quiet interval. The reconciler's terminal gate makes the
/// wake a no-op (it re-checks `observedGeneration` and returns without backend IO or
/// an error log) until the spec actually changes.
pub const TERMINAL_HEARTBEAT: Duration = Duration::from_secs(1800);

/// All errors a reconciler can surface. The exhaustive `class()` mapping is
/// what drives requeue timing — a new variant must be classified to compile.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A `kube::Client` API call failed (GET/PATCH/CREATE/DELETE). Transient.
    #[error("Kubernetes API error: {0}")]
    Kube(#[from] kube::Error),

    /// A kopia subprocess invocation failed. Transient (repo may be offline).
    #[error("kopia error: {0}")]
    Kopia(#[from] kopiur_kopia::KopiaError),

    /// Defensive re-validation (via `api::validate`) found a spec problem.
    /// Structural: the object will not reconcile until the user fixes it.
    #[error("validation error: {0}")]
    Validation(String),

    /// A required referenced object (Repository, SnapshotPolicy, …) was not
    /// found. Transient: it may appear shortly (GitOps apply ordering).
    #[error("missing dependency: {0}")]
    MissingDependency(String),

    /// A backend's `tls.caBundleRef` ConfigMap (or its key) was not found at
    /// resolution time ([`crate::io::resolve_backend_ca`]). Transient like
    /// [`Error::MissingDependency`] — GitOps apply ordering means the ConfigMap
    /// may appear shortly — but typed separately so reconcilers can surface the
    /// dedicated structural gate ([`kopiur_api::gates::MISSING_CA_BUNDLE_GATE`]):
    /// a bundle that never appears never self-heals, and doctor must see it.
    #[error("missing CA bundle: {0}")]
    MissingCaBundle(String),

    /// Blocked on a grant an admin applies out-of-band on ANOTHER object (e.g.
    /// the namespace `privileged-movers` opt-in annotation). The granting object
    /// is watched, so the grant re-enqueues the blocked CR the moment it lands —
    /// the requeue is only a watch-desync backstop, so it runs on the slow
    /// structural cadence instead of hot-looping every 30s until a human acts.
    #[error("waiting for a grant on another object: {0}")]
    BlockedOnGrant(String),

    /// A restore's `inheritSecurityContextFrom.snapshot` cannot resolve a
    /// recorded identity yet: the referenced `Snapshot` CR is missing, carries
    /// no `status.recorded`, or no CR matching the source identity exists (the
    /// catalog scan may still be running). Permanent-*shaped* — it clears only
    /// when the scan lands, the status is backfilled, or the spec changes — so
    /// it holds on the slow structural cadence (300s) instead of hot-looping;
    /// the restore reconciler writes the `MissingRecordedIdentity` condition +
    /// Warning Event before returning this, so the hold is never silent.
    #[error("missing recorded identity: {0}")]
    MissingRecordedIdentity(String),

    /// A `Snapshot`'s DIRECT source PVC (`spec.sources[].pvc`) does not exist
    /// at launch time. Permanent-*shaped* — no PVC watch exists on the Snapshot
    /// controller, and only a human recreating the PVC (or repointing the
    /// policy's `spec.sources`) clears it — so it holds on the slow structural
    /// cadence (300s) instead of hot-looping every 30-60s forever (issue #382;
    /// precedent: [`Error::MissingRecordedIdentity`]). The snapshot reconciler
    /// writes the `SourcePvcAvailable=False` gate condition + a transition-gated
    /// Warning Event before returning this, so the hold is never silent; after
    /// the missing-source deadline it flips the Snapshot terminally `Failed`
    /// instead of returning this at all. A vanished operator-staged claim
    /// (copyMethod Snapshot/Clone) is a restage race, NOT this error — it stays
    /// [`Error::MissingDependency`] (transient).
    #[error("missing source PVC: {0}")]
    MissingSourcePvc(String),

    /// A `mover.inheritSecurityContextFrom` naming a **live-pod** source
    /// (`workloadSelector`/`pvcConsumer`) resolved NOTHING to inherit — no pod
    /// matched the selector, the named container is absent, or the matched pod
    /// sets neither a container nor a pod-level `securityContext` — and the
    /// recipe pins no fallback identity to proceed on (issue #464).
    ///
    /// Permanent-*shaped*: nothing in kopiur scales a workload up, corrects a
    /// label selector, or invents the UID the data expects, so it holds on the
    /// slow structural cadence (300s) instead of hot-looping every 30s — the
    /// precedent is [`Error::MissingRecordedIdentity`], whose hold is the same
    /// shape one inherit mode over. The reconciler writes the
    /// `SecurityContextResolved=False` gate condition + a transition-gated
    /// Warning Event NAMING the selector before returning this, so the hold is
    /// never silent and never generic (before #464 it propagated as a bare
    /// [`Error::MissingDependency`] with no condition at all).
    ///
    /// Distinct from the `Fallback` path on purpose: when an explicit
    /// `mover.securityContext` DOES pin a `runAsUser`, that context stands in
    /// and the run PROCEEDS with an advisory `SecurityContextInherited=False`/
    /// `InheritFallback` report — never this error.
    #[error("mover securityContext could not be resolved: {0}")]
    InheritSourceMissing(String),

    /// JSON (de)serialization of a spec/status/work-spec failed. Structural.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// The mover Job builder refused ([`kopiur_mover::jobs::BuildJobError`]):
    /// either the work spec can't be JSON-encoded (structural) or it exceeds
    /// what a pod env var can carry (a pathological recipe — terminal until the
    /// spec shrinks, so it maps to Validation semantics via the error message).
    #[error("mover Job build failed: {0}")]
    BuildJob(#[from] kopiur_mover::jobs::BuildJobError),

    /// A catalog scan attempted EVERY planned discovered-row expiry, but some
    /// deletes failed (issue #476). Transient: the scan is deliberately not
    /// marked refreshed (`status.catalog.lastRefreshAt` is not stamped), and the
    /// failed scan stamps a fresh `catalog-scan-requested-at` token
    /// (`catalog::request_rescan_after_failed_scan`) — the generation arm is
    /// already spent by then, so that token is what actually re-arms the scan
    /// with `periodicRefresh` off. Expiry is monotonic
    /// — each retry only has fewer rows left — so a large first reclaim after an
    /// upgrade converges even if the apiserver throttles part of it.
    #[error(
        "catalog scan could not delete {failed} of {attempted} stale discovered Snapshot(s) \
         (first error: {first_error}); retrying. Fix: if this persists, check the API \
         server and that the operator can delete snapshots.kopiur.home-operations.com"
    )]
    CatalogExpiryIncomplete {
        /// Deletes that failed (404s count as done, not failed).
        failed: i64,
        /// Deletes attempted this scan.
        attempted: i64,
        /// The first failure, for the message.
        first_error: String,
    },

    /// The apiserver REJECTED a child object the operator built and applied
    /// (a Job, ConfigMap, Secret, …): HTTP `422 Invalid` (a field breaks a
    /// Kubernetes rule — most often a name or label value over 63 characters)
    /// or `413` (the object is too large). Produced only by [`crate::io::apply`]
    /// ([`crate::io::child_apply_error`]); every other apiserver answer stays
    /// [`Error::Kube`].
    ///
    /// Structural, not transient (#887): the operator rebuilds the SAME object
    /// from the SAME spec on every pass, so retrying cannot succeed — before
    /// this variant the 422 was a plain `Kube` error, retried every ~30-60s
    /// forever behind `Stalled=False`. A reconciler that owns the visible
    /// outcome (the restore mover Job) turns it into a terminal phase instead.
    #[error(
        "the API server rejected {kind} `{namespace}/{name}` that kopiur built for this \
         resource ({source}). Retrying cannot help: the object is rebuilt the same way from \
         the same spec every time. Fix: if a name is too long, shorten the owning resource's \
         name (names over 57 characters are the usual cause) and recreate it; otherwise fix \
         the field the message names. If every name is short, this is a kopiur bug: please \
         report it"
    )]
    ChildRejected {
        /// The rejected object's kind (`Job`, `ConfigMap`, …).
        kind: String,
        /// Its namespace (empty for a cluster-scoped object).
        namespace: String,
        /// Its name.
        name: String,
        /// The apiserver's answer (boxed: three names beside it would
        /// otherwise make every `Result<_, Error>` in the crate larger).
        #[source]
        source: Box<kube::Error>,
    },

    /// A cron expression failed to parse at scheduling time. Structural.
    #[error("invalid schedule: {0}")]
    InvalidSchedule(String),

    /// An object lacked a field the reconciler requires (e.g. `.metadata.name`).
    /// Structural.
    #[error("invariant violated: {0}")]
    Invariant(String),

    /// Self-managed webhook TLS setup failed on the **cluster IO** side: reading/
    /// writing the serving Secret or injecting `caBundle` into a webhook
    /// configuration ([`crate::webhook_tls`]). Transient — the webhook config or
    /// namespace may not exist yet at boot, and the periodic reconcile retries.
    /// Never fatal to the controller (degrade-not-crash): admission simply stays
    /// untrusted until it succeeds.
    ///
    /// Deliberately a `String`: each call site wraps a `kube::Error` with its own
    /// what/why context (which Secret, which configuration), and that composed
    /// message is the useful payload — a `{context, source}` struct would add
    /// ceremony without adding information. Failures from the pure cert-minting
    /// layer are the typed [`Error::WebhookCert`] instead.
    #[error("webhook TLS setup failed: {0}")]
    WebhookSetup(String),

    /// The pure cert-minting layer failed to produce the CA or serving leaf
    /// ([`crate::webhook_tls::CertError`]). Transient like [`Error::WebhookSetup`]
    /// (the periodic reconcile retries; admission stays untrusted, the controller
    /// never crashes), but typed so the `rcgen` source chain stays inspectable.
    #[error("webhook TLS setup failed: could not create the CA or serving certificate: {0}")]
    WebhookCert(#[from] crate::webhook_tls::CertError),
}

/// How a reconcile error should be re-driven — the classification that picks the
/// requeue behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Short retry (kopia/API/webhook outage, missing dependency, a *retryable*
    /// kopia class).
    Transient,
    /// Long retry, clamped (a spec/logic bug needing human intervention).
    Structural,
    /// A permanent failure that will not succeed on retry without a spec change
    /// (a *non-retryable* kopia class: `PermissionDenied`, `AuthFailure`,
    /// `AccessDenied`, `NotFound`, `Unknown`). Re-driven only on a long quiet
    /// heartbeat so we stop hammering the backend and flooding the logs.
    Terminal,
}

impl ErrorClass {
    /// The metric label string.
    pub fn label(self) -> &'static str {
        match self {
            ErrorClass::Transient => "transient",
            ErrorClass::Structural => "structural",
            ErrorClass::Terminal => "terminal",
        }
    }

    /// The requeue [`Action`] for this class. kube applies the returned delay
    /// verbatim (no implicit backoff), so this is the single source of cadence.
    pub fn action(self) -> Action {
        match self {
            ErrorClass::Transient => Action::requeue(TRANSIENT_BACKOFF),
            ErrorClass::Structural => Action::requeue(STRUCTURAL_BACKOFF),
            ErrorClass::Terminal => Action::requeue(TERMINAL_HEARTBEAT),
        }
    }
}

impl Error {
    /// Classify this error. Exhaustive `match` — a new variant cannot compile
    /// until it is given a class (the type-safety thesis, ADR §5.5).
    ///
    /// A kopia error is split on its own retry hint
    /// ([`kopiur_kopia::KopiaErrorClass::is_retryable`]): a transient backend blip
    /// (unreachable, locked) is [`Transient`](ErrorClass::Transient) and worth a
    /// 30 s retry, but a permanent failure (permission denied, wrong password) is
    /// [`Terminal`](ErrorClass::Terminal) — retrying it on a tight loop only spams.
    pub fn class(&self) -> ErrorClass {
        match self {
            Error::Kube(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. } => ErrorClass::Transient,
            Error::Kopia(e) => {
                if e.class().is_retryable() {
                    ErrorClass::Transient
                } else {
                    ErrorClass::Terminal
                }
            }
            Error::Validation(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            // #887: the apiserver refused an object we built; the next pass
            // rebuilds it identically, so a fast retry only spins.
            | Error::ChildRejected { .. } => ErrorClass::Structural,
        }
    }

    /// The HTTP status the apiserver answered with, when this error IS an
    /// apiserver answer ([`Error::Kube`] carrying a `Status`, or
    /// [`Error::ChildRejected`]). For call sites that branch on a code after
    /// an apply: matching `Error::Kube(kube::Error::Api(..))` alone would miss
    /// the 422s [`crate::io::apply`] now reports as `ChildRejected`.
    pub fn api_code(&self) -> Option<u16> {
        let kube = match self {
            Error::Kube(e) => e,
            Error::ChildRejected { source, .. } => source.as_ref(),
            Error::Kopia(_)
            | Error::Validation(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. } => return None,
        };
        match kube {
            kube::Error::Api(status) => Some(status.code),
            _ => None,
        }
    }

    /// Whether publishing a failure Event for this error is futile because the
    /// SAME kube client the Recorder rides cannot currently complete requests.
    ///
    /// During an apiserver outage every reconcile fails with a transport error
    /// at once; publishing a Warning about "the API server is unreachable" TO
    /// the unreachable API server only opens another doomed socket per failure
    /// (one of the fd-exhaustion amplifiers in the apiserver-outage incident).
    /// Everything that is NOT a kube transport failure keeps publishing — the
    /// Event is the user-visible breadcrumb, and for those the client works.
    /// Exhaustive `match` (ADR §5.5): a new variant cannot compile unclassified.
    pub fn event_publish_futile(&self) -> bool {
        match self {
            Error::Kube(e) => kube_error_is_transport(e),
            Error::Kopia(_)
            | Error::Validation(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. }
            | Error::ChildRejected { .. } => false,
        }
    }
}

/// Deterministic per-object transient requeue in
/// [[`TRANSIENT_BACKOFF`], 2×[`TRANSIENT_BACKOFF`]), seeded by a stable FNV
/// hash of `kind/namespace/name` ([`kopiur_api::jitter_offset`] — the repo's
/// croner-H convention: NO RNG, identical across restarts and HA replicas).
///
/// Why: a flat 30s requeue re-synchronizes every object that failed together
/// (an apiserver outage fails them ALL together) into one 30s retry wave.
/// Spreading OBJECTS across the window — rather than re-rolling per retry —
/// breaks the wave while keeping a given object's cadence stable and
/// debuggable. Scope honesty: watch-driven re-triggers (e.g. the re-list after
/// a watcher reconnects) override any requeue because the scheduler keeps the
/// EARLIER deadline, so this de-synchronizes steady-state REPEAT failures; the
/// recovery stampede itself is bounded by the reconcile-concurrency cap.
/// Structural/Terminal cadences stay fixed: structural failures wait on a
/// human spec fix (they don't correlate into waves) and terminal wakes are
/// no-op heartbeats behind the terminal gate.
pub(crate) fn jittered_transient_requeue(
    kind: &str,
    namespace: Option<&str>,
    name: &str,
) -> Duration {
    let seed = format!("{kind}/{}/{name}", namespace.unwrap_or(""));
    // slot_start_unix = 0: there is no schedule slot here; the seed alone
    // spreads objects. Whole-second resolution → 30 buckets over [30s, 60s).
    TRANSIENT_BACKOFF + kopiur_api::jitter_offset(&seed, 0, TRANSIENT_BACKOFF)
}

/// Transport/client-infrastructure failures, where an Event POST would ride
/// the same broken path the failing call just used. Exhaustive over the
/// `kube::Error` variants compiled under this workspace's kube features
/// (`client`, `rustls-tls`, `ws`) — `kube::Error` is not `#[non_exhaustive]`,
/// so a kube bump that adds a variant forces a classification decision here
/// instead of silently defaulting.
fn kube_error_is_transport(err: &kube::Error) -> bool {
    match err {
        // Futile: the client cannot complete ANY request right now — a dead or
        // unreachable endpoint (`Service` is the incident's
        // "ServiceError: client error (Connect)"), a connection that died
        // mid-stream, an unusable TLS/auth/config layer.
        kube::Error::Service(_)
        | kube::Error::HyperError(_)
        | kube::Error::ReadEvents(_)
        | kube::Error::RustlsTls(_)
        | kube::Error::TlsRequired
        | kube::Error::Auth(_)
        | kube::Error::InferConfig(_)
        | kube::Error::InferKubeconfig(_)
        | kube::Error::ProxyProtocolUnsupported { .. }
        | kube::Error::ProxyProtocolDisabled { .. } => true,
        // Publishable: the apiserver ANSWERED (`Api` — any code, including a
        // 429/500/503 from a half-alive control plane) or the failure is local
        // to THIS request's payload/URL — the transport itself works, so the
        // Warning Event both can and should reach the user.
        kube::Error::Api(_)
        | kube::Error::FromUtf8(_)
        | kube::Error::LinesCodecMaxLineLengthExceeded
        | kube::Error::HttpError(_)
        | kube::Error::SerdeError(_)
        | kube::Error::BuildRequest(_)
        | kube::Error::Discovery(_)
        | kube::Error::UpgradeConnection(_) => false,
    }
}

/// Result alias for reconcile functions.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Shared `error_policy` body: log, record the metric, surface the failure as
/// a Warning Event on the failing object, and requeue by class.
///
/// Each controller passes its CRD `kind` label so the metric is correctly
/// attributed, and the object so the Event has a `regarding` reference. This
/// keeps one classification/backoff/visibility policy across all reconcilers
/// (ADR §5.2): every kind's failures are visible in `kubectl get events`, not
/// only the ones with bespoke in-reconcile publishes.
///
/// The Event publish is fire-and-forget on the runtime (`error_policy` is
/// sync) and best-effort; repeats of the same failure aggregate into a single
/// Event object via the Recorder's dedup (see [`crate::io::event_ref`] for why
/// the reference must not carry a `resourceVersion`). Outside a tokio runtime
/// (pure unit tests) the publish is skipped — degrade, never panic.
pub fn error_policy_for<K>(kind: &str, obj: &K, err: &Error, ctx: &Context) -> Action
where
    K: kube::Resource<DynamicType = ()>,
{
    let class = err.class();
    ctx.metrics.record_error(kind, class.label());
    tracing::warn!(
        kind = kind,
        class = class.label(),
        error = %err,
        "reconcile error; requeueing"
    );
    if err.event_publish_futile() {
        // The client's transport is down: an Event POST would only open
        // another doomed socket against the same dead endpoint. Count the
        // drop so an outage is visible on /metrics even without Events.
        ctx.metrics.record_failure_event_dropped("transport");
        tracing::debug!(
            kind = kind,
            "skipping failure Event: the API connection is down"
        );
    } else {
        let event = crate::io::reconcile_failure_event(err, crate::io::operator_uid());
        let regarding = crate::io::event_ref(obj);
        crate::io::try_spawn_failure_publish(
            ctx.metrics.clone(),
            ctx.recorder.clone(),
            regarding,
            event,
        );
    }
    // Exhaustive on class (no `_ =>`): Transient gets the per-object jitter,
    // the other cadences stay exactly `class.action()` — see
    // [`jittered_transient_requeue`] for why only Transient is spread.
    match class {
        ErrorClass::Transient => {
            let meta = obj.meta();
            Action::requeue(jittered_transient_requeue(
                kind,
                meta.namespace.as_deref(),
                meta.name.as_deref().unwrap_or(""),
            ))
        }
        ErrorClass::Structural | ErrorClass::Terminal => class.action(),
    }
}

#[cfg(test)]
mod child_rejected_tests;
#[cfg(test)]
mod tests;
