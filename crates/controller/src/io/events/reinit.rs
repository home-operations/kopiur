//! The `allow-reinitialize` acknowledgement diagnostics (issue #435): the
//! messages for an ack that does NOT lead to a re-initialize, and their publish.

use super::*;

/// The `InvalidReinitializeAck` Warning's message (issue #435). Pure so its exact
/// text is asserted; volatile-free apart from the two annotation values, which are
/// the whole point of the message.
///
/// The `--overwrite` matters: the user already set the annotation once, and
/// `kubectl annotate` without it fails on an existing key.
pub fn invalid_reinitialize_ack_message(
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    expected: &str,
    found: &str,
) -> String {
    // Same producer as the block message's command, so a cluster-scoped object
    // can never grow a `-n` in one place and not the other.
    let ns = kopiur_mover::bootstrap::kubectl_namespace_flag(namespace);
    let annotation = kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION;
    format!(
        "The `{annotation}` annotation is `{found}` but status.uniqueId is `{expected}`, so it \
         is ignored and nothing is re-initialized. To discard the old repository's history, run: \
         kubectl annotate {kind} {name}{ns} {annotation}={expected} --overwrite"
    )
}

/// The `ReinitializeAckIgnoredRepositoryPresent` Normal message (issue #435):
/// the ack is valid, but there is nothing to re-initialize. Pure; volatile-free.
pub fn reinitialize_ack_ignored_message(kind: &str, unique_id: &str) -> String {
    let annotation = kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION;
    format!(
        "The `{annotation}` annotation matches this {kind}'s status.uniqueId (`{unique_id}`), \
         but the repository is present and healthy, so there is nothing to re-initialize and \
         nothing was wiped. You can remove the annotation."
    )
}

/// Publish the two informational outcomes of an `allow-reinitialize` annotation
/// that does NOT lead to a re-initialize (issue #435), or nothing at all — the
/// common case. One call site per reconciler, ahead of the backend match, so both
/// the mover path and the in-process bare path are covered by one writer.
///
/// * a MISMATCHED ack (present, a `uniqueId` is pinned, values differ) on a
///   repository that is **not** `Ready` is fail-safe-ignored, and would otherwise
///   be invisible: the condition message names the value kopiur expects, not the
///   one the user typed, so nothing on the object tells them why their annotation
///   did nothing.
/// * a VALID ack on a healthy repository is a no-op by design (a re-initialize is
///   only ever a response to an EMPTY backend), and saying so is what stops the
///   user from concluding the ack was silently dropped.
///
/// The `phase_is_ready` guard on the MISMATCH branch is the review's I2, and it
/// is the annotation's self-expiring contract made real: the instant a successful
/// re-initialize mints a new id, the ack the user applied (and quite reasonably
/// left in their GitOps manifest) stops matching the pin. Without the guard the
/// reward for doing exactly the right thing was a permanent Warning on a healthy
/// repository — visible in `kubectl describe`, `get events` and any
/// Warning-based alerting — for as long as the manifest carried the annotation.
/// A stale ack on a `Ready` repository is inert, so it is also silent; it becomes
/// worth reporting again only once the repository is in a state where an ack
/// could do something.
///
/// The `ReinitializeAckDormant` Warning message (review wave 2, finding 1a):
/// the ack is valid and the repository is off `Ready`, but the parked verdict is
/// not the wiped-repository one, so the ack does nothing — and says why. Pure;
/// volatile-free.
pub fn reinitialize_ack_dormant_message(kind: &str, unique_id: &str, verdict: &str) -> String {
    let annotation = kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION;
    format!(
        "The `{annotation}` annotation matches this {kind}'s status.uniqueId (`{unique_id}`), \
         but it has no effect yet: kopiur re-initializes only when the backend is reachable and \
         the repository is gone (Ready reason `RepositoryReinitializeBlocked`). The current \
         Ready reason is `{verdict}`. Fix that first; if the repository is then really gone, \
         the annotation takes effect on its own."
    )
}

/// Both references omit `resourceVersion` ([`event_ref`]), so the Recorder
/// aggregates the repeats a requeue produces into one series.
///
/// `arming` is the parked-verdict lock ([`crate::health::reinit_ack_arming`]):
/// a VALID ack on a non-`Ready` repository whose verdict is not the
/// wiped-repository one is dormant, and — being exactly the state in which a
/// user is waiting for it to act — gets a Warning naming the verdict.
#[allow(clippy::too_many_arguments)]
pub async fn publish_reinitialize_ack_diagnostics<K>(
    ctx: &Context,
    obj: &K,
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    phase_is_ready: bool,
    pinned_unique_id: Option<&str>,
    raw_ack: Option<&str>,
    arming: &crate::health::ReinitAckArming,
) where
    K: Resource<DynamicType = ()>,
{
    let Some(ack) = raw_ack.filter(|a| !a.is_empty()) else {
        return;
    };
    if crate::health::report_reinit_ack_mismatch(phase_is_ready, pinned_unique_id, Some(ack)) {
        let expected = pinned_unique_id.unwrap_or_default();
        publish_warning_event(
            ctx,
            obj,
            crate::consts::INVALID_REINITIALIZE_ACK_REASON,
            crate::consts::ACKNOWLEDGE_REINITIALIZE_ACTION,
            &invalid_reinitialize_ack_message(kind, name, namespace, expected, ack),
        )
        .await;
        return;
    }
    if let Some(verdict) = crate::health::report_reinit_ack_dormant(
        phase_is_ready,
        pinned_unique_id,
        Some(ack),
        arming,
    ) {
        publish_warning_event(
            ctx,
            obj,
            crate::consts::REINITIALIZE_ACK_DORMANT_REASON,
            crate::consts::ACKNOWLEDGE_REINITIALIZE_ACTION,
            &reinitialize_ack_dormant_message(kind, ack, &verdict),
        )
        .await;
        return;
    }
    // Valid, and the repository is healthy: seen, and deliberately doing nothing.
    if phase_is_ready && pinned_unique_id == Some(ack) {
        publish_normal_event(
            ctx,
            obj,
            crate::consts::REINITIALIZE_ACK_IGNORED_REPOSITORY_PRESENT_REASON,
            crate::consts::ACKNOWLEDGE_REINITIALIZE_ACTION,
            &reinitialize_ack_ignored_message(kind, ack),
        )
        .await;
    }
}
