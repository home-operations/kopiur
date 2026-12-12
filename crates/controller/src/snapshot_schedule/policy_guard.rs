//! The POLICY half of the schedule's failed-history prune guard (#871).
//!
//! A scheduled `Failed` child is a run of TWO folds: its schedule's
//! (`status.lastCompletedRun`) and its policy's per-cell
//! (`status.runOutcome.cells`). Pruning it before BOTH recorded it would erase
//! a failure one of them never counted — and the policy's cell would then
//! never see it. So the schedule ANDs [`policies_folded_through`] into its own
//! [`super::outcome::schedule_folded_through`], reading each candidate's
//! policy from the RECORDED status.
//!
//! **Fails closed.** A candidate whose policy cannot be read this pass (GET
//! error, not found, not yet in the cache) is kept — unless the per-cell
//! defence cap already holds `limit` newer failures of its cell, which keeps
//! the history bounded whatever the policy's state. A child with no
//! `policyRef` at all passes unconditionally — no policy can ever record it.

use std::collections::BTreeMap;
use std::sync::Arc;

use kube::{Api, ResourceExt};

use kopiur_api::{Snapshot, SnapshotPolicy};

use crate::context::Context;

/// `(namespace, name)` of a child's `SnapshotPolicy`.
type PolicyKey = (String, String);

/// The policy `child` ran: its `spec.policyRef`, defaulting the namespace to
/// the child's own.
fn policy_key_of(child: &Snapshot) -> Option<PolicyKey> {
    let pref = child.spec.policy_ref.as_ref()?;
    let ns = pref.namespace.clone().or_else(|| child.namespace())?;
    Some((ns, pref.name.clone()))
}

/// Read each distinct policy owning one of `candidates` — from the synced
/// `SnapshotPolicy` reflector store when there is one, else a live GET. A
/// policy that cannot be read is simply absent from the map, which
/// [`policies_folded_through`] reads as "not folded" (fail closed).
pub(super) async fn candidate_policies(
    ctx: &Context,
    candidates: &[&Snapshot],
) -> BTreeMap<PolicyKey, SnapshotPolicy> {
    let mut out = BTreeMap::new();
    let keys: std::collections::BTreeSet<PolicyKey> =
        candidates.iter().filter_map(|c| policy_key_of(c)).collect();
    for (ns, name) in keys {
        let found = match ctx.synced_config_store() {
            Some(store) => store
                .state()
                .iter()
                .find(|p| p.namespace().as_deref() == Some(ns.as_str()) && p.name_any() == name)
                .map(|p| SnapshotPolicy::clone(Arc::as_ref(p))),
            None => {
                let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &ns);
                match api.get_opt(&name).await {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(policy = %format!("{ns}/{name}"), error = %e, "could not read the SnapshotPolicy of a Failed scheduled Snapshot, so it is kept this pass (its policy may not have recorded it yet); retrying next reconcile");
                        None
                    }
                }
            }
        };
        if let Some(p) = found {
            out.insert((ns, name), p);
        }
    }
    out
}

/// **Pure.** Whether `child`'s policy has recorded it, or never will
/// ([`crate::snapshot_policy::policy_cells_folded_through`] over the policy's
/// recorded `status.runOutcome`, with `population` — this schedule's children
/// — for the per-cell defence cap). A child whose policy is not in `policies`
/// fails CLOSED except for that cap, which needs only the children, so failure
/// history stays bounded even while a policy is unreadable.
pub(super) fn policies_folded_through<'a>(
    policies: &'a BTreeMap<PolicyKey, SnapshotPolicy>,
    population: &'a [Snapshot],
    limit: u32,
) -> impl Fn(&Snapshot) -> bool + 'a {
    move |child| match policy_key_of(child) {
        None => true,
        Some(key) => crate::snapshot_policy::policy_cells_folded_through(
            policies.get(&key),
            population,
            limit,
        )(child),
    }
}
