//! Cluster-side half of selector expansion (#346).
//!
//! The decisions — which source governs a run, what its kopia path is, what a
//! fanned-out child is called, and whether two matched PVCs would collide onto
//! one path — are pure and live in [`kopiur_api::expand`], because the CLI
//! expands selectors too (`kubectl kopiur snapshot now`) and cannot depend on
//! this crate. Only the listing lives here.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{Namespace, PersistentVolumeClaim};
use kopiur_api::SnapshotPolicy;
use kopiur_api::snapshot::PvcTargetRef;
use kube::ResourceExt;
use kube::api::{Api, ListParams};

use crate::error::{Error, Result};

pub use kopiur_api::expand::{
    EffectiveSource, ExpandedMember, effective_source, expand_sources, fanout_child_name,
    finalize_pvc_matches, identity_source_path, pvc_selector_namespaces, source_kopia_path,
    strategy_for,
};

/// Match every `pvcSelector` source of `policy` against live PVCs.
///
/// Returns `source index -> matched PVCs`, sorted for determinism (the child
/// names are derived from it, and a reordering would look like churn).
///
/// Namespace scoping is [`kopiur_api::expand::pvc_selector_namespaces`]: always
/// exactly the policy's own namespace (a mover Pod can only mount PVCs there);
/// `matchNames` naming any other namespace is a validation error. The same rule
/// gates the client-side `snapshot now`, so the two can never plan differently.
pub async fn match_pvcs(
    client: &kube::Client,
    policy: &SnapshotPolicy,
) -> Result<BTreeMap<usize, Vec<PvcTargetRef>>> {
    let policy_ns = policy.namespace().unwrap_or_default();
    let mut out: BTreeMap<usize, Vec<PvcTargetRef>> = BTreeMap::new();

    for (index, source) in policy.spec.sources.iter().enumerate() {
        let Some(selector) = source.pvc_selector.as_ref() else {
            continue;
        };
        let namespaces = pvc_selector_namespaces(&policy_ns, selector).map_err(|e| {
            Error::Validation(format!("SnapshotPolicy `{}`: {e}", policy.name_any()))
        })?;
        let label_selector = selector
            .label_selector
            .as_ref()
            .map(kopiur_api::expand::label_selector_string)
            .unwrap_or_default();

        let mut found: Vec<PvcTargetRef> = Vec::new();
        for ns in &namespaces {
            let api: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), ns);
            let mut lp = ListParams::default();
            if !label_selector.is_empty() {
                lp = lp.labels(&label_selector);
            }
            for pvc in api.list(&lp).await?.items {
                let Some(name) = pvc.metadata.name.clone() else {
                    continue;
                };
                found.push(PvcTargetRef {
                    namespace: ns.clone(),
                    name,
                });
            }
        }
        // Deterministic order: the child names derive from this.
        out.insert(index, finalize_pvc_matches(found));
    }
    Ok(out)
}

/// Best-effort check that a namespace exists, for a clearer message than an
/// empty match. Only used on the cluster-scoped path.
pub async fn namespace_exists(client: &kube::Client, ns: &str) -> bool {
    let api: Api<Namespace> = Api::all(client.clone());
    api.get_opt(ns).await.ok().flatten().is_some()
}

#[cfg(test)]
mod tests;
