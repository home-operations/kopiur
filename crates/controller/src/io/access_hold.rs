//! An object that cannot use its repository until somebody edits one of the two
//! ([`Error::repository_unusable`]) gets a condition and not only an Event: the
//! repository's spec does not say how to reach it or under what name kopia records
//! snapshots there, its URL changed without an acknowledgement, or it is behind a
//! kopia server that cannot do what the object asks for.
//!
//! Admission refuses most of these, so this is for objects stored without the
//! webhook. The repository is often still marked `Ready`: it is parked with its
//! phase untouched.

use k8s_openapi::NamespaceResourceScope;
use kube::runtime::controller::Action;
use kube::{Api, Resource, ResourceExt};
use serde::de::DeserializeOwned;

use super::{ReadyOutcome, rewrite_live_conditions, set_ready, upsert_condition};
#[cfg(doc)]
use crate::error::Error;
use crate::error::Result;

/// The condition that reports the hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldCondition {
    /// The object cannot do its work: `Ready=False`, still reconciling. The next
    /// pass that gets through writes `Ready` again.
    Ready,
    /// The object itself is done and only this follow-up waits (`Pinned` on a
    /// finished `Snapshot`).
    Only(&'static str),
}

/// Pass `result` on, after reporting an unreadable repository on `obj`'s
/// conditions. Every other error is left to its own reporting.
///
/// A failed write is logged, never returned: it must not replace the pass's own
/// error.
pub async fn surface_unreadable_repository<K>(
    client: &kube::Client,
    obj: &K,
    condition: HeldCondition,
    result: Result<Action>,
) -> Result<Action>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + serde::Serialize
        + DeserializeOwned
        + std::fmt::Debug,
{
    let unusable = result.as_ref().err().and_then(|e| e.repository_unusable());
    let (Some((reason, message)), Some(namespace)) = (unusable, obj.namespace()) else {
        return result;
    };
    let api: Api<K> = Api::namespaced(client.clone(), &namespace);
    let (name, generation) = (obj.name_any(), obj.meta().generation);
    let written = rewrite_live_conditions(&api, &name, |live| {
        let next = match condition {
            HeldCondition::Ready => set_ready(
                live,
                generation,
                ReadyOutcome::Reconciling,
                reason,
                &message,
            ),
            HeldCondition::Only(type_) => {
                upsert_condition(live, type_, false, reason, &message, generation)
            }
        };
        (next != live).then_some(next)
    })
    .await;
    if let Err(e) = written {
        tracing::warn!(
            kind = %K::kind(&()), %name, error = %e,
            "could not report the unreadable repository; the next pass retries"
        );
    }
    result
}

#[cfg(test)]
mod tests;
