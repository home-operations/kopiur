//! Kubernetes Event publishing for every reconciler — the low-level publish
//! primitive and its typed helpers — plus the failure taxonomies whose
//! Warnings they carry: note composition ([`notes`]), reconcile failures
//! ([`failure`]), bootstrap outcomes ([`bootstrap`], [`bootstrap_failure`],
//! [`seed`]) and the `allow-reinitialize` diagnostics ([`reinit`]).

use k8s_openapi::api::core::v1::ObjectReference;
use kube::Resource;
use kube::runtime::events::EventType::{Normal, Warning};
use kube::runtime::events::{Event, EventType, Recorder};
use tracing::Instrument;

use kopiur_kopia::KopiaErrorClass;

use crate::consts::{
    CHECK_CREDENTIALS_ACTION, CHECK_REFERENCES_ACTION, MISSING_CREDENTIALS_REASON,
};
use crate::context::Context;

mod bootstrap;
mod bootstrap_failure;
mod failure;
mod notes;
mod reinit;
mod seed;

pub use bootstrap::*;
pub use bootstrap_failure::*;
pub(crate) use failure::*;
pub(crate) use notes::*;
pub use reinit::*;
pub use seed::*;

/// `obj.object_ref(&())` with `resource_version` stripped — the reference every
/// Event publish must use as `regarding`.
///
/// The kube-runtime Recorder aggregates repeats of the same Event (within its
/// dedup TTL) into one object with a climbing `series.count`, keyed in part on
/// the `regarding` reference. The cache key's `Hash` ignores
/// `resource_version`, but its derived `PartialEq` compares the full
/// `ObjectReference` — so a reference carrying the object's current (churning)
/// `resourceVersion` mints a brand-new Event object on every repeat instead of
/// aggregating the series. Stripping it here keeps repeated identical failures
/// at exactly one Event object.
pub(crate) fn event_ref<K>(obj: &K) -> ObjectReference
where
    K: Resource<DynamicType = ()>,
{
    ObjectReference {
        resource_version: None,
        ..obj.object_ref(&())
    }
}

/// The `Event` every publish helper sends: a `type_` Event with `reason`,
/// `action` and `note`, and no `secondary` object. Pure so its shape is tested.
pub(crate) fn build_event(type_: EventType, reason: &str, action: &str, note: String) -> Event {
    Event {
        type_,
        reason: reason.to_string(),
        note: Some(note),
        action: action.to_string(),
        secondary: None,
    }
}

/// The single low-level Event publish primitive every helper in this module
/// (and every reconciler that publishes on a pre-built reference) funnels
/// through. `regarding` must omit `resourceVersion` (see [`event_ref`]) so the
/// Recorder aggregates repeats into one series. Best-effort: a failed publish
/// is logged, never fatal — a dropped Event must not fail a reconcile or change
/// requeue behaviour.
pub(crate) async fn publish_event(
    recorder: &Recorder,
    regarding: &ObjectReference,
    type_: EventType,
    reason: &str,
    action: &str,
    note: impl Into<String>,
) {
    let event = build_event(type_, reason, action, note.into());
    if let Err(e) = recorder.publish(&event, regarding).await {
        tracing::warn!(
            error = %e,
            event_type = ?type_,
            reason,
            regarding = regarding.name.as_deref().unwrap_or("<unknown>"),
            "failed to publish event"
        );
    }
}

/// Emit a `Warning` Event on `obj` so an actionable message is visible via
/// `kubectl describe`/`get events`, not only in the controller log. Best-effort: a
/// publish failure is logged, never fatal.
pub async fn publish_warning_event<K>(
    ctx: &Context,
    obj: &K,
    reason: &str,
    action: &str,
    message: &str,
) where
    K: Resource<DynamicType = ()>,
{
    let regarding = event_ref(obj);
    publish_event(&ctx.recorder, &regarding, Warning, reason, action, message).await;
}

/// Name an unreadable `status.phase` in the log before this build acts on the
/// object anyway.
///
/// Every phase enum decodes an unrecognized string into an `Unknown` variant
/// rather than failing the typed watch (see `kopiur_api::common`'s
/// `phase_serde!`, which documents the full policy). A reconciler that then
/// re-derives and OVERWRITES that phase is doing the right thing — parking
/// forever would strand the object, including for a legacy value no upgrade
/// will ever explain — but only where re-driving is idempotent:
///
/// - `Restore` — the source is pinned in `status.resolved` and never
///   re-resolved, so a re-drive restores the same snapshot to the same target.
/// - `Repository` / `ClusterRepository` — connect is idempotent.
/// - `Maintenance` manual run — the Job name is keyed on the request timestamp.
/// - `RepositoryReplication` — the Job name is keyed on the due slot, so a
///   re-drive adopts the in-flight run instead of minting a second one.
///
/// `Snapshot` is deliberately NOT in that list: a `Snapshot` is its own run, so
/// re-driving one would mint a second mover Job and a second kopia snapshot.
/// That reconciler holds instead (`run_decision` ⇒ `Wait`, log + slow requeue).
///
/// The overwrite is only defensible if it is never silent, which is what this
/// is for. Call it at the reconciler's entry, before the first status write.
/// (Log, not Event: this fires per reconcile pass and has no transition to
/// dedupe against; the holds that WEDGE get conditions + Events instead —
/// `ScheduleRunnable` is the one such gate today.)
pub fn warn_unreadable_phase(kind: &str, namespace: &str, name: &str, phase: &str) {
    tracing::warn!(
        kind,
        namespace,
        name,
        phase,
        "unrecognized status.phase (likely written by a newer operator); re-deriving and \
         overwriting it. Finish the operator upgrade."
    );
}

/// Emit a `Normal` Event on `obj` so an informational message is visible via
/// `kubectl describe`/`get events`, not only in the controller log. The `Normal`
/// counterpart to [`publish_warning_event`]: used for expected, non-error
/// milestones (e.g. auto-adoption re-attaching discovered snapshots, M6).
/// Best-effort: a publish failure is logged, never fatal.
pub async fn publish_normal_event<K>(
    ctx: &Context,
    obj: &K,
    reason: &str,
    action: &str,
    message: &str,
) where
    K: Resource<DynamicType = ()>,
{
    let regarding = event_ref(obj);
    publish_event(&ctx.recorder, &regarding, Normal, reason, action, message).await;
}

/// Emit a `Warning` Event on an explicit [`ObjectReference`], for a referent the
/// reconciler does not hold as a typed object — e.g. the deletion finalizer
/// warning about a malformed `allow-mass-deletion` ack on the repository CR it
/// only resolved a [`ResolvedRepository`](super::ResolvedRepository) for. The
/// reference MUST omit `resourceVersion` (build it from stable fields) so the
/// Recorder aggregates repeats into one series — see [`event_ref`]. Best-effort.
pub async fn publish_warning_event_on_ref(
    ctx: &Context,
    regarding: &ObjectReference,
    reason: &str,
    action: &str,
    message: &str,
) {
    publish_event(&ctx.recorder, regarding, Warning, reason, action, message).await;
}

/// Emit a `Warning` Event for a missing credentials Secret (see
/// [`publish_warning_event`]).
pub async fn publish_missing_creds_event<K>(ctx: &Context, obj: &K, message: &str)
where
    K: Resource<DynamicType = ()>,
{
    publish_warning_event(
        ctx,
        obj,
        MISSING_CREDENTIALS_REASON,
        CHECK_CREDENTIALS_ACTION,
        message,
    )
    .await;
}

/// Emit a `Warning` Event for a missing workload-identity ServiceAccount (see
/// [`publish_warning_event`]).
pub async fn publish_missing_sa_event<K>(ctx: &Context, obj: &K, message: &str)
where
    K: Resource<DynamicType = ()>,
{
    publish_warning_event(
        ctx,
        obj,
        crate::consts::MISSING_SERVICE_ACCOUNT_REASON,
        CHECK_CREDENTIALS_ACTION,
        message,
    )
    .await;
}

/// Emit a `Warning` Event for a missing `tls.caBundleRef` ConfigMap (see
/// [`publish_warning_event`]). The reason matches
/// [`kopiur_api::gates::MISSING_CA_BUNDLE_GATE`], the structural gate the
/// Snapshot/Restore reconcilers write alongside this Event.
pub async fn publish_missing_ca_bundle_event<K>(ctx: &Context, obj: &K, message: &str)
where
    K: Resource<DynamicType = ()>,
{
    publish_warning_event(
        ctx,
        obj,
        crate::consts::MISSING_CA_BUNDLE_REASON,
        CHECK_REFERENCES_ACTION,
        message,
    )
    .await;
}

/// Emit a `Normal` Event on an explicit [`ObjectReference`] — the `Normal`
/// counterpart to [`publish_warning_event_on_ref`] (e.g. a grown cache PVC reported
/// on its owner, #613). The reference must omit `resourceVersion`. Best-effort.
pub async fn publish_normal_event_on_ref(
    ctx: &Context,
    regarding: &ObjectReference,
    reason: &str,
    action: &str,
    message: &str,
) {
    publish_event(&ctx.recorder, regarding, Normal, reason, action, message).await;
}

/// Publish a Warning Event on `regarding` with a pre-composed `(reason, action,
/// note)` for every backend/bootstrap warning; `name` (the repository) rides on
/// the span so a failed publish's log line still names it. Best-effort.
async fn publish_warning(
    ctx: &Context,
    regarding: &ObjectReference,
    name: &str,
    reason: &str,
    action: &str,
    note: String,
) {
    publish_event(&ctx.recorder, regarding, Warning, reason, action, note)
        .instrument(tracing::warn_span!("publish_warning", repo = %name))
        .await;
}

/// Surface a repository connect/create failure as a Warning Event on the CR, so
/// *what* the backend rejected (e.g. S3 "Access Denied") is visible from
/// `kubectl get events` / `describe` and not buried in a status condition. The
/// Event `reason` is the kopia class (matching the `Bootstrapped=False`
/// condition). Best-effort: a failed publish is logged, never fatal.
pub async fn publish_backend_failure(
    ctx: &Context,
    regarding: &ObjectReference,
    name: &str,
    class: KopiaErrorClass,
    message: &str,
) {
    let (action, note) = backend_failure_event(class, message, operator_uid());
    publish_warning(ctx, regarding, name, class.as_str(), action, note).await;
}

#[cfg(test)]
mod tests;
