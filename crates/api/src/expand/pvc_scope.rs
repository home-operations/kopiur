//! Which namespaces a `pvcSelector` may list PVCs in, and the canonical order of
//! what it matched — the one rule the controller's selector expansion and the
//! client-side `snapshot now` (CLI + console) share, so they can never plan
//! different children for the same policy.

use crate::error::ValidationError;
use crate::snapshot::PvcTargetRef;
use crate::snapshot_policy::PvcSelector;

/// The namespaces one `pvcSelector` covers: always exactly the policy's own.
///
/// * absent `namespaceSelector`, or empty `matchNames` → `[policy_ns]`;
/// * `matchNames` naming only `policy_ns` → `[policy_ns]` (tolerated at runtime
///   for policies that predate the admission rule);
/// * any other name → `Err`.
///
/// A mover Pod can only mount PersistentVolumeClaims in its OWN namespace — a
/// Kubernetes invariant, not a kopiur limitation. The Job runs in the
/// `Snapshot`'s namespace, which is the policy's, so a PVC matched elsewhere
/// could never be mounted. Accepting it is not even a clean failure: with a
/// SAME-NAMED PVC present locally, the mover would silently snapshot the wrong
/// volume under the matched one's identity. Admission
/// ([`crate::validate`]) is stricter still and refuses any non-empty
/// `matchNames`; this is the defensive runtime check for objects that bypassed
/// it.
pub fn pvc_selector_namespaces(
    policy_ns: &str,
    selector: &PvcSelector,
) -> Result<Vec<String>, ValidationError> {
    let foreign: Vec<&String> = selector
        .namespace_selector
        .as_ref()
        .map(|n| n.match_names.iter().filter(|n| *n != policy_ns).collect())
        .unwrap_or_default();
    if !foreign.is_empty() {
        return Err(ValidationError::InvalidFieldValue {
            field: "pvcSelector.namespaceSelector.matchNames".to_string(),
            reason: format!(
                "asks for namespace(s) {foreign:?}, but a mover Pod can only mount PVCs in its \
                 own namespace (`{policy_ns}`). Fix: use one SnapshotPolicy per namespace; they \
                 can share a repository."
            ),
        });
    }
    Ok(vec![policy_ns.to_string()])
}

/// Put a selector's matched PVCs in canonical order — sorted by
/// `(namespace, name)`, duplicates removed. Child names derive from this order,
/// so a reordering between runs would look like churn.
pub fn finalize_pvc_matches(mut found: Vec<PvcTargetRef>) -> Vec<PvcTargetRef> {
    found.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    found.dedup();
    found
}
