//! Reconcile-failure Events: mapping an [`Error`] to its Warning, and the
//! bounded, best-effort publish that `error_policy` fires.

use super::*;

use k8s_openapi::api::core::v1::ObjectReference;
use kube::runtime::events::EventType::Warning;
use kube::runtime::events::Recorder;

use kopiur_api::Diagnostic;

use crate::consts::{
    APPLY_GRANT_ACTION, BLOCKED_ON_GRANT_REASON, CHECK_API_SERVER_ACTION, CHECK_REFERENCES_ACTION,
    CHECK_WEBHOOK_CONFIGURATION_ACTION, FIX_SCHEDULE_ACTION, FIX_SPEC_ACTION,
    INVALID_SCHEDULE_REASON, INVALID_SPEC_REASON, INVARIANT_VIOLATED_REASON, KUBE_API_ERROR_REASON,
    MISSING_DEPENDENCY_REASON, REPORT_ISSUE_ACTION, SERIALIZATION_FAILED_REASON,
    WEBHOOK_SETUP_FAILED_REASON,
};
use crate::error::Error;

/// A pre-composed Warning Event for a failed reconcile: the `(reason, action,
/// note)` triple [`error_policy_for`](crate::error::error_policy_for) publishes
/// on the failing object. The note is already clamped to
/// [`EVENT_NOTE_MAX_BYTES`].
pub(crate) struct FailureEvent {
    /// Machine-readable cause (a kopia class label or a `*_REASON` const).
    pub reason: &'static str,
    /// The remediation hint (a `*_ACTION` const).
    pub action: &'static str,
    /// The human note: what failed, why, and how to fix it.
    pub note: String,
}

/// Map a reconcile [`Error`] to the Warning Event surfaced on the failing
/// object. Exhaustive over `Error` — **no `_ =>` arm** — so a new error variant
/// cannot compile until it is given an Event decision (ADR §5.5), exactly like
/// `Error::class()` forces a requeue decision.
///
/// A kopia failure reuses the per-class remediation machinery
/// ([`backend_failure_event`]) so its Event is identical in shape to the
/// bootstrap-failure ones (reason = the kopia class). Every other variant pairs
/// the error's own message with a short, stable remediation hint. `uid` is the
/// operator's effective UID (see [`operator_uid`]), forwarded to the
/// `PermissionDenied` hint.
pub(crate) fn reconcile_failure_event(err: &Error, uid: u32) -> FailureEvent {
    let (reason, action, note): (&'static str, &'static str, String) = match err {
        Error::Kopia(e) => {
            let class = e.class();
            let (action, note) = backend_failure_event(class, &e.to_string(), uid);
            (class.as_str(), action, note)
        }
        Error::Kube(e) => (
            KUBE_API_ERROR_REASON,
            CHECK_API_SERVER_ACTION,
            Diagnostic::new("a Kubernetes API call failed during reconcile")
                .because(kube_error_brief(&e.to_string()).to_string())
                .fix(
                    "usually transient and retried automatically; if it persists, check the API \
                     server and the operator's RBAC",
                )
                .to_string(),
        ),
        Error::Validation(_) => (
            INVALID_SPEC_REASON,
            FIX_SPEC_ACTION,
            format!("{err}. Fix the field named above and re-apply."),
        ),
        // Their messages already end in the fix.
        Error::Route(_) | Error::RepositoryParked(_) | Error::ServerRepositoryRefused(_) => {
            (INVALID_SPEC_REASON, FIX_SPEC_ACTION, err.to_string())
        }
        // The cause's reason and action, with the message that names the way out.
        Error::SnapshotCleanupBlocked { source, hint } => {
            let cause = reconcile_failure_event(source, uid);
            (cause.reason, cause.action, hint.clone())
        }
        // Same user contract as Validation: the run cannot start until the
        // recipe shrinks (or, for the never-in-practice serialize arm, until
        // the version skew is fixed) — the message carries the what/why/fix.
        Error::BuildJob(_) => (
            INVALID_SPEC_REASON,
            FIX_SPEC_ACTION,
            format!("{err}. The run will not start until this is fixed."),
        ),
        Error::MissingDependency(_) => (
            MISSING_DEPENDENCY_REASON,
            CHECK_REFERENCES_ACTION,
            format!(
                "{err}. Create it, or fix the reference in the spec; kopiur retries automatically."
            ),
        ),
        // The `tls.caBundleRef` ConfigMap (or its key) is absent. Same retry
        // semantics as MissingDependency, but its own reason so the Event
        // matches the structural gate (`MISSING_CA_BUNDLE_GATE`) the Snapshot/
        // Restore reconcilers write for it.
        Error::MissingCaBundle(_) => (
            crate::consts::MISSING_CA_BUNDLE_REASON,
            CHECK_REFERENCES_ACTION,
            format!(
                "{err}. Create the ConfigMap or fix tls.caBundleRef; kopiur retries automatically."
            ),
        ),
        Error::BlockedOnGrant(_) => (
            BLOCKED_ON_GRANT_REASON,
            APPLY_GRANT_ACTION,
            format!(
                "{err}. An administrator must apply the grant named above; this object then \
                 reconciles automatically."
            ),
        ),
        Error::MissingRecordedIdentity(_) => (
            crate::consts::MISSING_RECORDED_IDENTITY_REASON,
            crate::consts::SET_EXPLICIT_MOVER_CONTEXT_ACTION,
            // Some causes already carry a fix; do not state it twice.
            if err.to_string().contains("Fix:") {
                err.to_string()
            } else {
                format!(
                    "{err}. Fix: set mover.securityContext, or remove \
                     inheritSecurityContextFrom.snapshot."
                )
            },
        ),
        // A live-pod `inheritSecurityContextFrom` resolved nothing and no
        // fallback identity is pinned (#464). Same reason as the structural gate
        // (`INHERIT_SOURCE_MISSING_GATE`) both reconcilers write for it, so the
        // Event and the condition read as one signal. The resolver's message
        // already names the selector and the three levers, so the note only adds
        // the park/re-check contract.
        Error::InheritSourceMissing(_) => (
            kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON,
            crate::consts::SCALE_WORKLOAD_OR_PIN_MOVER_UID_ACTION,
            // The hold message already states the park/re-check contract.
            err.to_string(),
        ),
        // The DIRECT source PVC is gone. Same reason as the structural gate
        // (`SOURCE_PVC_MISSING_GATE`) the snapshot reconciler writes for it, so
        // the Event and the condition read as one signal.
        Error::MissingSourcePvc(_) => (
            crate::consts::SOURCE_PVC_MISSING_REASON,
            crate::consts::RECREATE_SOURCE_PVC_ACTION,
            // The message already carries its own fix (snapshot::mod builds it).
            err.to_string(),
        ),
        Error::Serialization(_) => (
            SERIALIZATION_FAILED_REASON,
            REPORT_ISSUE_ACTION,
            format!(
                "{err}. This is likely a bug in kopiur — please report it together with this \
                 object's YAML."
            ),
        ),
        Error::InvalidSchedule(_) => (
            INVALID_SCHEDULE_REASON,
            FIX_SCHEDULE_ACTION,
            format!("{err}. Fix the cron expression (five fields, e.g. `0 3 * * *`)."),
        ),
        Error::Invariant(_) => (
            INVARIANT_VIOLATED_REASON,
            REPORT_ISSUE_ACTION,
            format!(
                "{err}. This is likely a bug in kopiur — please report it together with this \
                 object's YAML."
            ),
        ),
        // The apiserver refused an object the operator built (#887). The
        // message already carries what/why/fix; the hold is structural.
        Error::ChildRejected { .. } => (
            crate::consts::CHILD_REJECTED_REASON,
            FIX_SPEC_ACTION,
            err.to_string(),
        ),
        // The message already carries what/why/fix; the scan retries on its own.
        Error::CatalogExpiryIncomplete { .. } => (
            crate::consts::CATALOG_EXPIRY_INCOMPLETE_REASON,
            CHECK_API_SERVER_ACTION,
            err.to_string(),
        ),
        Error::WebhookSetup(_) | Error::WebhookCert(_) => (
            WEBHOOK_SETUP_FAILED_REASON,
            CHECK_WEBHOOK_CONFIGURATION_ACTION,
            format!(
                "{err}. The webhook is unusable until TLS setup succeeds (retried automatically). \
                 Check the webhook configuration and the operator's RBAC on Secrets and webhook \
                 configurations."
            ),
        ),
    };
    FailureEvent {
        reason,
        action,
        note: truncate_for_note(&note, EVENT_NOTE_MAX_BYTES),
    }
}

/// Process-wide permit pool for reconcile-failure Event publishes. `static`
/// so a permit acquired here is `SemaphorePermit<'static>` and can move into
/// the spawned publish task. Sized by
/// [`crate::config::MAX_INFLIGHT_FAILURE_EVENT_PUBLISHES`].
static FAILURE_EVENT_PERMITS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(crate::config::MAX_INFLIGHT_FAILURE_EVENT_PUBLISHES);

/// Spawn a best-effort, BOUNDED failure-Event publish; returns whether it was
/// spawned. Bounds both dimensions an apiserver outage attacks:
///
/// - **count** — a process-wide permit pool; on saturation the Event is
///   DROPPED (debug log + `kopiur_controller_failure_events_dropped` metric),
///   never queued, so a failure storm cannot pile up unbounded tasks/sockets;
/// - **hold time** — each publish runs under
///   [`crate::config::FAILURE_EVENT_PUBLISH_TIMEOUT`], so a half-alive
///   apiserver that accepts-then-stalls cannot pin permits (and their
///   sockets) until the 295s client write timeout.
///
/// Outside a tokio runtime (pure unit tests) the publish is skipped — degrade,
/// never panic, matching the old fire-and-forget behavior.
pub(crate) fn try_spawn_failure_publish(
    metrics: crate::metrics::Metrics,
    recorder: Recorder,
    regarding: ObjectReference,
    event: FailureEvent,
) -> bool {
    try_spawn_failure_publish_with(&FAILURE_EVENT_PERMITS, metrics, recorder, regarding, event)
}

/// [`try_spawn_failure_publish`] with an injectable permit pool, so tests use
/// a private leaked `Semaphore` and never contend with the global one (fully
/// deterministic saturation — no `#[serial]`, no timing).
pub(crate) fn try_spawn_failure_publish_with(
    permits: &'static tokio::sync::Semaphore,
    metrics: crate::metrics::Metrics,
    recorder: Recorder,
    regarding: ObjectReference,
    event: FailureEvent,
) -> bool {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return false;
    };
    let Ok(permit) = permits.try_acquire() else {
        metrics.record_failure_event_dropped("saturated");
        tracing::debug!(
            reason = event.reason,
            "dropping failure Event: too many publishes in flight"
        );
        return false;
    };
    handle.spawn(async move {
        // Held for the publish lifetime; dropping it (completion OR timeout)
        // frees the slot.
        let _permit = permit;
        let deadline = crate::config::FAILURE_EVENT_PUBLISH_TIMEOUT;
        if tokio::time::timeout(deadline, publish_failure(recorder, regarding, event))
            .await
            .is_err()
        {
            metrics.record_failure_event_dropped("timeout");
            tracing::debug!(
                timeout = ?deadline,
                "failure Event publish timed out; dropped"
            );
        }
    });
    true
}

/// Publish a [`FailureEvent`] as a Warning on `regarding`. Owned arguments so
/// the sync `error_policy` can fire-and-forget it on the runtime (`tokio::spawn`).
/// Best-effort: a failed publish is logged, never fatal — a dropped Event must
/// not change requeue behavior.
pub(crate) async fn publish_failure(
    recorder: Recorder,
    regarding: ObjectReference,
    event: FailureEvent,
) {
    let FailureEvent {
        reason,
        action,
        note,
    } = event;
    publish_event(&recorder, &regarding, Warning, reason, action, note).await;
}
