//! Pod predicates shared by every "which pod represents this workload / volume"
//! decision — the controller's security-context inheritance and node
//! colocation, the webhook's compatibility checks, and the mover's stream
//! source — so they can never drift on what "running", "mounts this claim" or
//! "kopiur's own pod" means.

use k8s_openapi::api::core::v1::{Pod, PodSpec};

/// Whether a pod's `status.phase` is `Running` (no status ⇒ `false`).
pub fn pod_is_running(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|s| s.phase.as_deref())
        .is_some_and(|ph| ph == "Running")
}

/// Order candidate pods deterministically: `Running` first, then by
/// `(namespace, name)`. A representative-pod pick that depends on apiserver list
/// order can flip between reconciles, HA leaders and restarts — for identity
/// inheritance that means a mover writing as a different UID run to run.
pub fn sort_running_first(pods: &mut [&Pod]) {
    pods.sort_by_cached_key(|p| {
        (
            !pod_is_running(p),
            p.metadata.namespace.clone().unwrap_or_default(),
            p.metadata.name.clone().unwrap_or_default(),
        )
    });
}

/// Does this pod mount `claim_name` via a `persistentVolumeClaim` volume? The canonical
/// scanner — the controller's colocation logic reuses this so the two never drift.
pub fn pod_mounts_claim(pod: &Pod, claim_name: &str) -> bool {
    pod.spec
        .as_ref()
        .is_some_and(|s| pod_spec_mounts_claim(s, claim_name))
}

/// Does this pod spec (a pod's, or a Job's pod template's) declare a
/// `persistentVolumeClaim` volume for `claim_name`? The one claim-mount scanner
/// behind [`pod_mounts_claim`] and the controller's Job-level checks.
pub fn pod_spec_mounts_claim(spec: &PodSpec, claim_name: &str) -> bool {
    spec.volumes.as_deref().unwrap_or_default().iter().any(|v| {
        v.persistent_volume_claim
            .as_ref()
            .is_some_and(|pvc| pvc.claim_name == claim_name)
    })
}

/// Whether a pod is a kopiur-managed object (carries `app.kubernetes.io/managed-by=kopiur`).
/// A mover Job's pod mounts the source PVC too, so consumer-discovery and compatibility
/// reasoning must exclude these — otherwise the mover would be compared against (or inherit
/// from) itself. The single definition, shared by the controller and webhook.
pub fn is_managed_by_kopiur(pod: &Pod) -> bool {
    pod.metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(crate::consts::MANAGED_BY_LABEL))
        .map(|v| v == crate::consts::MANAGED_BY_VALUE)
        .unwrap_or(false)
}
