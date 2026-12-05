//! **Central execution** (`ClusterRepository.spec.execution.mode: Central`):
//! a backup's mover Job runs in the operator namespace instead of beside its
//! source PVC.
//!
//! A pod can only mount a PVC of its own namespace, so the data crosses over
//! through the one volume primitive that can: the CSI `VolumeSnapshot` is cut in
//! the workload namespace (as `copyMethod: Snapshot` always does), and the staged
//! PVC is provisioned from it in the operator namespace through a cross-namespace
//! `spec.dataSourceRef` (KEP-3294, the alpha `CrossNamespaceVolumeDataSource`
//! feature), authorized by a `ReferenceGrant` the operator creates beside the
//! `VolumeSnapshot`.
//!
//! Two consequences shape everything here:
//!
//! - **No owner references.** An owner must share its dependent's namespace, so
//!   the Job and the staged PVC cannot be owned by the `Snapshot` CR. They carry
//!   [`CENTRAL_SNAPSHOT_UID_LABEL`] instead, the `Snapshot` pins their location in
//!   `status.job` before either exists, and its finalizer deletes them.
//! - **The API server drops what it does not understand.** With the feature gate
//!   off, kube-apiserver clears the whole `dataSourceRef` and admits the claim as
//!   an EMPTY volume: a backup of it would succeed and contain nothing. So the
//!   stored claim is read back and refused unless it still carries the
//!   cross-namespace reference ([`cross_namespace_ref_survived`]).

use std::collections::BTreeMap;

use kube::Api;

use super::apply::delete_if_present;
use super::mover::derived_mover_name;
use crate::error::{Error, Result};

mod grant;
mod identity;
mod placement;
mod policy;
mod protection;
mod restore;
mod site;
mod source;

pub use grant::*;
pub use identity::*;
pub use placement::*;
pub use policy::*;
pub use protection::*;
pub use restore::*;
pub use site::*;
pub use source::*;

/// Label on every object central execution creates outside the `Snapshot`'s
/// namespace, carrying the `Snapshot`'s UID. It stands in for the owner reference
/// those objects cannot have: an object whose label names another `Snapshot` is
/// never adopted, mounted, or deleted on this one's behalf.
pub const CENTRAL_SNAPSHOT_UID_LABEL: &str = "kopiur.home-operations.com/snapshot-uid";
/// Annotation naming the `Snapshot` (`<namespace>/<name>`) a central object
/// belongs to. An annotation because a `Snapshot` name can exceed the 63-byte
/// label-value limit.
pub const CENTRAL_SNAPSHOT_ANNOTATION: &str = "kopiur.home-operations.com/snapshot";

/// The restore-side counterpart of [`CENTRAL_SNAPSHOT_UID_LABEL`].
pub use kopiur_api::consts::CENTRAL_RESTORE_UID_LABEL;
/// Annotation naming the `Restore` (`<namespace>/<name>`) a central object
/// belongs to.
pub const CENTRAL_RESTORE_ANNOTATION: &str = "kopiur.home-operations.com/restore";

/// The policy-side counterpart of [`CENTRAL_SNAPSHOT_UID_LABEL`]: the UID of the
/// `SnapshotPolicy` a central verification Job serves.
pub const CENTRAL_POLICY_UID_LABEL: &str = "kopiur.home-operations.com/policy-uid";
/// Annotation naming the `SnapshotPolicy` (`<namespace>/<name>`) a central
/// object belongs to.
pub const CENTRAL_POLICY_ANNOTATION: &str = "kopiur.home-operations.com/policy";

/// The source cannot be backed up centrally (wrong copy method or source shape).
pub const REASON_CENTRAL_UNSUPPORTED: &str = "CentralExecutionUnsupported";
/// This install cannot run movers centrally (no operator namespace, or a
/// namespaced install).
pub const REASON_CENTRAL_UNAVAILABLE: &str = "CentralExecutionUnavailable";
/// kube-apiserver dropped the staged PVC's cross-namespace `dataSourceRef`.
pub const REASON_CROSS_NAMESPACE_DISABLED: &str = "CrossNamespaceDataSourceDisabled";
/// The Gateway API `ReferenceGrant` CRD is not installed.
pub const REASON_REFERENCE_GRANT_MISSING: &str = "ReferenceGrantCRDMissing";
/// A central object of the derived name belongs to a different `Snapshot`.
pub const REASON_CENTRAL_NAME_CONFLICT: &str = "CentralObjectNameConflict";

/// Distinguishing suffix of the dedicated central mover identity, as the chart's
/// `kopiur.centralMoverName` helper appends it.
const CENTRAL_MOVER_SUFFIX: &str = "central-mover";

/// The dedicated central mover identity's name, derived from the generic mover
/// role name the same way [`super::stream_mover_name`] is. Keep in lockstep with
/// the chart's `kopiur.centralMoverName` helper.
pub fn central_mover_name(base: &str) -> String {
    derived_mover_name(base, CENTRAL_MOVER_SUFFIX)
}

/// The name of a persistent cache PVC in the operator namespace, for the owner
/// `owner_name` (UID `owner_uid`): a legible prefix of the owner's name plus the
/// full 64-bit FNV-1a of `<owner_uid>/<key>`. `key` tells the owner's claims
/// apart: the repository for a `SnapshotPolicy` (a kopia cache holds the state
/// of ONE repository), the mover Job for a `Restore`. The hash is over the UID,
/// not the name: owners of every namespace share the operator namespace, and a
/// re-created owner must not find the claim of the one it replaced. A UID
/// holds no `/`, so the first `/` always ends it. Bounded by the 63-byte label
/// limit.
pub fn central_cache_pvc_name(owner_name: &str, owner_uid: &str, key: &str) -> String {
    const PREFIX: &str = "kopiur-cache-";
    let hash = crate::naming::wide_hash(&format!("{owner_uid}/{key}"));
    let keep = 63 - PREFIX.len() - (hash.len() + 1);
    let slug: String = owner_name.chars().take(keep).collect();
    format!("{PREFIX}{}-{hash}", slug.trim_end_matches(['-', '.']))
}

/// Labels + annotations marking `meta` as belonging to the `Snapshot`
/// `snapshot_ns/snapshot_name` (UID `uid`), and dropping the owner reference a
/// cross-namespace object must not carry (the garbage collector treats an owner
/// it cannot find in the dependent's namespace as gone and deletes the dependent).
pub fn mark_central(
    meta: &mut kube::core::ObjectMeta,
    snapshot_ns: &str,
    snapshot_name: &str,
    uid: &str,
) {
    meta.owner_references = None;
    meta.labels
        .get_or_insert_with(BTreeMap::new)
        .insert(CENTRAL_SNAPSHOT_UID_LABEL.to_string(), uid.to_string());
    meta.annotations.get_or_insert_with(BTreeMap::new).insert(
        CENTRAL_SNAPSHOT_ANNOTATION.to_string(),
        format!("{snapshot_ns}/{snapshot_name}"),
    );
}

/// Whether a central object found under this run's derived name is this run's.
/// The name embeds a 64-bit hash of `<namespace>/<name>`, so a mismatch means a
/// hash collision or a recreated `Snapshot` whose predecessor's object is still
/// terminating: either way it holds someone else's data.
pub fn is_ours(meta: &kube::core::ObjectMeta, uid: &str) -> bool {
    meta.labels
        .as_ref()
        .and_then(|l| l.get(CENTRAL_SNAPSHOT_UID_LABEL))
        .is_some_and(|v| v == uid)
}

/// Whether `meta` is a central object of ANY run, backup or restore. No
/// in-namespace run owns such an object, whatever its name.
pub fn has_central_mark(meta: &kube::core::ObjectMeta) -> bool {
    meta.labels.as_ref().is_some_and(|l| {
        l.contains_key(CENTRAL_SNAPSHOT_UID_LABEL)
            || l.contains_key(CENTRAL_RESTORE_UID_LABEL)
            || l.contains_key(CENTRAL_POLICY_UID_LABEL)
    })
}

/// The message for a central object that belongs to another `Snapshot`.
pub fn name_conflict_message(kind: &str, namespace: &str, name: &str) -> String {
    format!(
        "{kind} `{namespace}/{name}` already exists and belongs to a different Snapshot, so this \
         backup will not use it. It is usually the remains of a deleted Snapshot of the same name \
         that is still being cleaned up. Fix: wait for it to be deleted (or delete it), then \
         create a new Snapshot"
    )
}

/// Delete a central mover Job (and, by cascade, its pods) on `Snapshot` deletion.
/// Idempotent and 404-tolerant; a Job of that name that belongs to another
/// `Snapshot` is left alone.
pub async fn delete_central_job(
    client: &kube::Client,
    site: &CentralSite,
    uid: &str,
) -> Result<()> {
    let jobs: Api<k8s_openapi::api::batch::v1::Job> =
        Api::namespaced(client.clone(), &site.namespace);
    let Some(job) = jobs.get_opt(&site.job_name).await? else {
        return Ok(());
    };
    if !is_ours(&job.metadata, uid) {
        return Ok(());
    }
    let dp = kube::api::DeleteParams::background();
    delete_if_present(&jobs, &site.job_name, &dp).await
}

/// Delete parameters that remove exactly the object `meta` describes: its UID
/// is a precondition, so an object that replaced it under the same name is left
/// alone. Background propagation, so a Job's pods go with it.
pub fn delete_exactly(meta: &kube::core::ObjectMeta) -> kube::api::DeleteParams {
    kube::api::DeleteParams {
        propagation_policy: Some(kube::api::PropagationPolicy::Background),
        preconditions: Some(kube::api::Preconditions {
            uid: meta.uid.clone(),
            resource_version: None,
        }),
        ..Default::default()
    }
}

/// Delete exactly the object `meta` describes ([`delete_exactly`]: by name, its
/// UID a precondition, background propagation), so an object that replaced it
/// under the same name is left alone. For deletes in the operator namespace,
/// where a name alone does not say whose object it is. A 404, and a failed
/// precondition (409), both mean that object is no longer there — the goal.
pub async fn delete_exact<K>(api: &Api<K>, meta: &kube::core::ObjectMeta) -> Result<()>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let Some(name) = meta.name.as_deref() else {
        return Ok(());
    };
    match api.delete(name, &delete_exactly(meta)).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => Ok(()),
        Err(e) => Err(Error::Kube(e)),
    }
}

/// [`delete_exact`] every object `params` lists through `api`. Idempotent and
/// 404/409-tolerant; the first other error stops the sweep and propagates.
pub async fn delete_all_exact<K>(api: &Api<K>, params: &kube::api::ListParams) -> Result<()>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    for obj in api.list(params).await?.items {
        delete_exact(api, kube::Resource::meta(&obj)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
