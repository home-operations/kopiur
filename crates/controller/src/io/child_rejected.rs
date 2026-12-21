//! Surfacing [`Error::ChildRejected`] on the owning resource (#887): the ONE
//! mapping from "the apiserver refused an object kopiur built" to a visible,
//! non-terminal `Stalled=True` condition, shared by every reconciler.
//!
//! A `422 Invalid` is not always permanent. A field-validation failure is (the
//! same spec rebuilds the same object), but a ValidatingAdmissionPolicy or
//! webhook denial answers with the same code and reason, and so does a
//! collision with an existing object's immutable field (a RoleBinding's
//! `roleRef`); both clear when an admin acts. So the rejection stays on the
//! slow structural retry, and this module makes it visible meanwhile and
//! clears it once a pass gets through.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};
use serde::de::DeserializeOwned;

use crate::consts::{CHILD_REJECTED_REASON, MOVER_LAUNCH_REJECTED_REASON, STALLED_CONDITION};
use crate::error::{Error, Result};

/// Which object of a launch the apiserver refused. Each gets its own reason
/// and fix: telling a user to shorten a name is only ever right for the Job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectedChild {
    /// A mover `Job`.
    MoverJob,
    /// A mover's `ServiceAccount`/`Role`/`RoleBinding`: an object of that
    /// name already exists with an immutable field (`roleRef`) we cannot set.
    MoverIdentity,
    /// A credentials `Secret` or work-spec `ConfigMap` a mover loads.
    MoverInputs,
    /// A kopia cache `PersistentVolumeClaim` (`mover.cache`).
    CacheClaim,
    /// Any other kind (reported generically, with the apiserver's words).
    Other,
}

impl RejectedChild {
    /// Classify the rejected object's `kind` (as carried by
    /// [`Error::ChildRejected`]). **Pure.** The catch-all is deliberate: the
    /// input is an open set of Kubernetes kind names, not a kopiur enum.
    pub fn of_kind(kind: &str) -> Self {
        match kind {
            "Job" => Self::MoverJob,
            "ServiceAccount" | "Role" | "RoleBinding" => Self::MoverIdentity,
            "Secret" | "ConfigMap" => Self::MoverInputs,
            "PersistentVolumeClaim" => Self::CacheClaim,
            _ => Self::Other,
        }
    }

    /// The `Stalled` condition reason.
    pub fn reason(self) -> &'static str {
        match self {
            Self::MoverJob | Self::Other => CHILD_REJECTED_REASON,
            Self::MoverIdentity | Self::MoverInputs | Self::CacheClaim => {
                MOVER_LAUNCH_REJECTED_REASON
            }
        }
    }

    /// The "how to fix it" half of the message.
    fn fix(self) -> &'static str {
        match self {
            Self::MoverJob => {
                "Fix: if the API server names a field, correct it in this resource's spec or \
                 its repository's `moverDefaults`. If it names none, an admission policy (a \
                 ValidatingAdmissionPolicy or a webhook) denied the Job: change the policy, or \
                 the mover setting it objects to"
            }
            Self::MoverIdentity => {
                "Fix: an object of that name already exists in the namespace with a field \
                 Kubernetes will not let kopiur change (a RoleBinding's `roleRef` is \
                 immutable), or an admission policy denied it. Delete that object so kopiur \
                 can recreate it, or change the policy"
            }
            Self::MoverInputs => {
                "Fix: the mover's credentials Secret or work spec was refused, usually for \
                 size, or by an admission policy. Check the repository's credential Secrets"
            }
            Self::CacheClaim => {
                "Fix: correct `mover.cache` (or the repository's `moverDefaults.cache`), for \
                 example its capacity or storage class"
            }
            Self::Other => {
                "Fix: correct the field the API server names, or the admission policy that \
                 denied it. If nothing explains it, report it as a kopiur bug"
            }
        }
    }
}

/// Whether the apiserver's answer carries FIELD-validation causes
/// (`status.details.causes`). **Pure.**
///
/// This is what tells a rejection the same spec will always reproduce (an
/// invalid name or label value: the apiserver lists the offending fields) from
/// one an admin can clear (an admission-policy denial carries no causes).
pub fn has_field_causes(err: &kube::Error) -> bool {
    crate::error::kube_api_status(err)
        .and_then(|status| status.details.as_ref())
        .is_some_and(|details| !details.causes.is_empty())
}

/// The `Stalled=True` message for a rejected child of a `owner_kind`: what
/// (which object, refused), why (the apiserver's own words), the fix for that
/// kind of object, and that it retries and clears by itself. **Pure.** `None`
/// for any error but [`Error::ChildRejected`].
pub fn child_rejected_message(owner_kind: &str, err: &Error) -> Option<(RejectedChild, String)> {
    let Error::ChildRejected {
        kind,
        namespace,
        name,
        source,
    } = err
    else {
        return None;
    };
    let rejected = RejectedChild::of_kind(kind);
    Some((
        rejected,
        format!(
            "the API server rejected {kind} `{namespace}/{name}`, which kopiur built for this \
             {owner_kind} ({source}). {}. kopiur retries every 5 minutes, and this condition \
             clears by itself once the object is accepted",
            rejected.fix()
        ),
    ))
}

/// Whether `condition` is a standing child rejection written here: the
/// non-terminal `Stalled=True` that [`crate::io::set_ready`] must not erase
/// and that terminal-state checks must not mistake for a final failure.
pub fn is_child_rejection(condition: &Condition) -> bool {
    condition.type_ == STALLED_CONDITION
        && condition.status == "True"
        && (condition.reason == CHILD_REJECTED_REASON
            || condition.reason == MOVER_LAUNCH_REJECTED_REASON)
}

/// Whether `conditions` carry a `Stalled=True` that is a FINAL verdict, as
/// opposed to a standing child rejection ([`is_child_rejection`]) that the
/// operator is still retrying. **Pure.**
pub fn terminally_stalled(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .any(|c| c.type_ == STALLED_CONDITION && c.status == "True" && !is_child_rejection(c))
}

/// **Pure.** `existing` with `Stalled=True`/`reason`/`message` upserted, or
/// `None` when it already says exactly that (so a rejection that repeats every
/// 5 minutes writes once, not every pass).
pub(crate) fn child_rejected_conditions(
    existing: &[Condition],
    reason: &str,
    message: &str,
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    let standing = existing.iter().any(|c| {
        is_child_rejection(c)
            && c.reason == reason
            && c.message == message
            && c.observed_generation == generation
    });
    if standing {
        return None;
    }
    Some(super::upsert_condition(
        existing,
        STALLED_CONDITION,
        true,
        reason,
        message,
        generation,
    ))
}

/// **Pure.** `existing` with a standing child rejection cleared
/// (`Stalled=False`/`NotStalled`), or `None` when none is standing — the
/// overwhelmingly common case, which therefore writes nothing.
pub(crate) fn child_rejected_heal_conditions(
    existing: &[Condition],
    generation: Option<i64>,
) -> Option<Vec<Condition>> {
    if !existing.iter().any(is_child_rejection) {
        return None;
    }
    Some(super::upsert_condition(
        existing,
        STALLED_CONDITION,
        false,
        "NotStalled",
        "the API server accepted the object it had rejected",
        generation,
    ))
}

/// Wrap one reconcile pass's `result`: surface a child rejection on `obj`,
/// or clear a standing one once a pass completes. Returns `result` untouched.
///
/// - `Err(ChildRejected)`: upsert `Stalled=True` with the rejected object's
///   reason ([`RejectedChild::reason`]) and a what/why/fix message. The error
///   still propagates, so the pass requeues on the structural cadence and
///   `error_policy` still publishes its Warning Event.
/// - `Ok`: the pass got through every apply it reached, so a standing
///   rejection is cleared.
/// - any other `Err`: nothing is known about the rejected object; left as is.
///
/// Both writes are guarded read-modify-writes on the LIVE conditions
/// ([`crate::io::rewrite_live_conditions`]): this runs after the reconciler's
/// own status patches. A failure to write is logged, never returned: it must
/// not replace the pass's own result.
pub async fn surface_child_rejection<K>(
    api: &Api<K>,
    obj: &K,
    result: Result<Action>,
) -> Result<Action>
where
    K: Resource<DynamicType = ()> + Clone + serde::Serialize + DeserializeOwned + std::fmt::Debug,
{
    let name = obj.name_any();
    let generation = obj.meta().generation;
    let written = match &result {
        Err(err) => match child_rejected_message(&K::kind(&()), err) {
            Some((rejected, message)) => {
                crate::io::rewrite_live_conditions(api, &name, |live| {
                    child_rejected_conditions(live, rejected.reason(), &message, generation)
                })
                .await
            }
            None => Ok(false),
        },
        Ok(_) if standing_in_store_copy(obj) => {
            crate::io::rewrite_live_conditions(api, &name, |live| {
                child_rejected_heal_conditions(live, generation)
            })
            .await
        }
        Ok(_) => Ok(false),
    };
    if let Err(err) = written {
        tracing::warn!(
            kind = %K::kind(&()),
            %name,
            error = %err,
            "could not update the child-rejection condition; the next pass retries"
        );
    }
    result
}

/// [`surface_child_rejection`] for a NAMESPACED kind: the `Api` is built from
/// `obj`'s own namespace. An object without one (never true for a namespaced
/// CR the apiserver served) has nowhere to write, so `result` passes through.
pub async fn surface_child_rejection_in_namespace<K>(
    client: &kube::Client,
    obj: &K,
    result: Result<Action>,
) -> Result<Action>
where
    K: Resource<DynamicType = (), Scope = k8s_openapi::NamespaceResourceScope>
        + Clone
        + serde::Serialize
        + DeserializeOwned
        + std::fmt::Debug,
{
    match obj.namespace() {
        Some(namespace) => {
            let api = Api::namespaced(client.clone(), &namespace);
            surface_child_rejection(&api, obj, result).await
        }
        None => result,
    }
}

/// Whether the reconcile-start copy of `obj` shows a standing child
/// rejection: the cheap pre-check that keeps the heal off the healthy path
/// (no GET, no write). A copy that lags behind the rejection's own write only
/// defers the heal to the next pass.
fn standing_in_store_copy<K: serde::Serialize>(obj: &K) -> bool {
    let status = serde_json::to_value(obj)
        .ok()
        .and_then(|v| v.get("status").cloned());
    super::conditions_from_status(status.as_ref())
        .iter()
        .any(is_child_rejection)
}
