//! Central objects of a `SnapshotPolicy` (its verification Jobs and cache
//! PVCs): marking them and reaping them from the policy's finalizer.

use super::*;

use k8s_openapi::api::core::v1::PersistentVolumeClaim;

/// Mark `meta` as a central object of the `SnapshotPolicy`
/// `policy_ns/policy_name` (UID `uid`), and drop the owner reference a
/// cross-namespace object must not carry. See [`mark_central`].
pub fn mark_central_policy(
    meta: &mut kube::core::ObjectMeta,
    policy_ns: &str,
    policy_name: &str,
    uid: &str,
) {
    meta.owner_references = None;
    meta.labels
        .get_or_insert_with(BTreeMap::new)
        .insert(CENTRAL_POLICY_UID_LABEL.to_string(), uid.to_string());
    meta.annotations.get_or_insert_with(BTreeMap::new).insert(
        CENTRAL_POLICY_ANNOTATION.to_string(),
        format!("{policy_ns}/{policy_name}"),
    );
}

/// Whether a central object belongs to the `SnapshotPolicy` with UID `uid`.
pub fn is_policys(meta: &kube::core::ObjectMeta, uid: &str) -> bool {
    meta.labels
        .as_ref()
        .and_then(|l| l.get(CENTRAL_POLICY_UID_LABEL))
        .is_some_and(|v| v == uid)
}

/// Delete every central Job of the `SnapshotPolicy` with UID `policy_uid` (its
/// verification Jobs; their pods cascade). Called from the policy's finalizer,
/// because no owner reference reaches these Jobs. Idempotent and 404-tolerant.
pub async fn reap_central_policy_jobs(
    client: &kube::Client,
    central_ns: &str,
    policy_uid: &str,
) -> Result<()> {
    let selector = format!("{CENTRAL_POLICY_UID_LABEL}={policy_uid}");
    let params = kube::api::ListParams::default().labels(&selector);
    let jobs: Api<k8s_openapi::api::batch::v1::Job> = Api::namespaced(client.clone(), central_ns);
    delete_all_exact(&jobs, &params).await?;
    Ok(())
}

/// Delete every central cache PVC of the `SnapshotPolicy` with UID
/// `policy_uid`. Called from the policy's finalizer, because no owner reference
/// reaches these claims. A claim that a mover pod still mounts goes when that
/// pod ends (`kubernetes.io/pvc-protection`). Idempotent and 404-tolerant.
pub async fn reap_central_policy_cache_pvcs(
    client: &kube::Client,
    central_ns: &str,
    policy_uid: &str,
) -> Result<()> {
    let selector = format!("{CENTRAL_POLICY_UID_LABEL}={policy_uid}");
    let params = kube::api::ListParams::default().labels(&selector);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), central_ns);
    delete_all_exact(&pvcs, &params).await?;
    Ok(())
}
