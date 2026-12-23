//! Recording a [`ServerReconciled`] on the owning repository: the
//! `status.server` pin, the legacy-cleanup condition, and the Event for a
//! rotated generated password. Shared by `Repository` and `ClusterRepository`
//! so the two cannot drift.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::{Api, Resource, ResourceExt};
use serde::de::DeserializeOwned;

use super::legacy::LegacyReap;
use super::reconcile::{ServerOutcome, ServerReconciled, server_status_json};
use crate::consts::{
    LEGACY_SERVER_OBJECTS_REAPED_CONDITION, LEGACY_SERVER_OBJECTS_REAPED_REASON,
    LEGACY_SERVER_REAP_FAILED_REASON, READ_NEW_SERVER_PASSWORD_ACTION,
    SERVER_PASSWORD_REGENERATED_REASON,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// **Pure.** `existing` with the legacy-cleanup condition brought in line
/// with `unsettled`, or `None` when nothing changes:
///
/// - a failure → `LegacyServerObjectsReaped=False` with the failure's own
///   what/why/fix message (rewritten only when the message changes);
/// - no failure while the condition is `False` → `True`;
/// - no failure and no such condition → `None`. A repository that never had
///   legacy objects never grows the condition.
pub(super) fn legacy_reap_conditions(
    existing: &[Condition],
    unsettled: Option<&Error>,
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    let standing = existing
        .iter()
        .find(|c| c.type_ == LEGACY_SERVER_OBJECTS_REAPED_CONDITION);
    let (status, reason, message) = match (unsettled, standing) {
        (Some(err), standing) => {
            let message = err.to_string();
            if standing.is_some_and(|c| c.status == "False" && c.message == message) {
                return None;
            }
            (false, LEGACY_SERVER_REAP_FAILED_REASON, message)
        }
        (None, Some(c)) if c.status != "True" => (
            true,
            LEGACY_SERVER_OBJECTS_REAPED_REASON,
            "the web-UI server objects left under their old names are gone".to_string(),
        ),
        (None, Some(_) | None) => return None,
    };
    Some(io::upsert_condition(
        existing,
        LEGACY_SERVER_OBJECTS_REAPED_CONDITION,
        status,
        reason,
        &message,
        generation,
    ))
}

/// **Pure.** Whether this pass's own copy of the repository shows a
/// legacy-cleanup condition transition to write ([`legacy_reap_conditions`]
/// over `obj`'s conditions).
///
/// The gate in front of the guarded write, whose first step is a live GET of
/// the repository. In the steady state — the sweep had nothing to do and the
/// repository carries no condition, or one already healed — there is no
/// transition, and every server pass of every repository (a
/// [`ServerOutcome::Noop`] included) would otherwise pay that GET to learn so.
///
/// `obj` is the copy the reconcile started from, so it can trail the live
/// object. That only DEFERS a write: a condition written by an earlier pass
/// reaches the next pass's copy through the same watch that triggers it, and
/// the write itself still builds on the live array. An object that cannot be
/// serialized is treated as "may need a write", so the live path decides.
fn legacy_reap_needs_write<K: serde::Serialize>(obj: &K, legacy: &LegacyReap) -> bool {
    let Ok(value) = serde_json::to_value(obj) else {
        return true;
    };
    let standing = io::conditions_from_status(value.get("status"));
    legacy_reap_conditions(&standing, legacy.unsettled.as_ref(), None).is_some()
}

/// Surface one legacy sweep on `obj`: the condition (a guarded write on the
/// LIVE conditions, skipped when [`legacy_reap_needs_write`] sees nothing to
/// change), and one Normal Event when the sweep deleted the old
/// generated-password Secret. Best-effort: a failure to record is logged and
/// the sweep's own outcome is unaffected.
pub async fn record_legacy_reap<K>(ctx: &Context, api: &Api<K>, obj: &K, legacy: &LegacyReap)
where
    K: Resource<DynamicType = ()> + Clone + serde::Serialize + DeserializeOwned + std::fmt::Debug,
{
    let name = obj.name_any();
    if legacy_reap_needs_write(obj, legacy) {
        let generation = obj.meta().generation;
        let written = io::rewrite_live_conditions(api, &name, |live| {
            legacy_reap_conditions(live, legacy.unsettled.as_ref(), generation)
        })
        .await;
        if let Err(err) = written {
            tracing::warn!(
                repo = %name,
                error = %err,
                "could not record the legacy web-UI server cleanup on the repository's status"
            );
        }
    }
    if let Some(old) = &legacy.rotated_password_from {
        io::publish_normal_event(
            ctx,
            obj,
            SERVER_PASSWORD_REGENERATED_REASON,
            READ_NEW_SERVER_PASSWORD_ACTION,
            &server_password_regenerated_message(old),
        )
        .await;
    }
}

/// **Pure.** The Event message for a rotated generated password.
pub(super) fn server_password_regenerated_message(old_secret: &str) -> String {
    format!(
        "the generated web-UI password Secret `{old_secret}`, left under a name that is no \
         longer used, was deleted, and the server now uses a NEW generated password. The old \
         password no longer works. Read the new one from the Secret named in \
         `status.server.generatedSecretRef`"
    )
}

/// Apply a [`ServerReconciled`] to its repository: patch `status.server`,
/// record the legacy sweep, and return whether the reconcile may carry on.
///
/// `Err` only for [`ServerOutcome::TeardownIncomplete`]: the teardown must be
/// retried until its legacy objects are gone, and returning the sweep's error
/// is what requeues it (and publishes it as a Warning Event). On the ensure
/// path a failed sweep does NOT fail the reconcile — the server itself is up,
/// the sweep runs again on every pass, and the condition says what is left.
pub async fn settle_server<K>(
    ctx: &Context,
    api: &Api<K>,
    obj: &K,
    reconciled: ServerReconciled,
) -> Result<()>
where
    K: Resource<DynamicType = ()> + Clone + serde::Serialize + DeserializeOwned + std::fmt::Debug,
{
    let ServerReconciled { outcome, legacy } = reconciled;
    if let Some(status) = server_status_json(&outcome) {
        io::patch_status(api, &obj.name_any(), status).await?;
    }
    record_legacy_reap(ctx, api, obj, &legacy).await;
    match (outcome, legacy.unsettled) {
        (ServerOutcome::TeardownIncomplete, Some(err)) => Err(err),
        (ServerOutcome::TeardownIncomplete, None) => Err(Error::Invariant(
            "a web-UI server teardown was reported incomplete without a reason".into(),
        )),
        (ServerOutcome::Active(_) | ServerOutcome::Cleared | ServerOutcome::Noop, _) => Ok(()),
    }
}
