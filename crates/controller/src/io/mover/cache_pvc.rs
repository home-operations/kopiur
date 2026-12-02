//! Ensuring a persistent kopia cache PVC: create, grow (#613), or report what
//! is in the way.

use k8s_openapi::api::core::v1::{
    PersistentVolumeClaim, PersistentVolumeClaimSpec, VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use kube::api::PostParams;
use kube::core::ObjectMeta;
use kube::{Api, ResourceExt};

use super::{CACHE_PVC_COMPONENT, CACHE_PVC_COMPONENT_LABEL, CachePvcOwner, is_leaving};
use crate::error::{Error, Result};
use crate::io::child_labels;

/// What [`ensure_cache_pvc`] did about an existing cache PVC's size (#613).
/// Kubernetes can grow a PVC (when its StorageClass allows expansion) but never
/// shrink one, so a changed `mover.cache.capacity` lands in exactly one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachePvcResize {
    /// Just created, or already at the requested size: nothing to do.
    Unchanged,
    /// The requested capacity was larger and the claim was grown to it. The volume
    /// itself resizes asynchronously (CSI resizer / kubelet).
    Expanded {
        /// The claim's previous request.
        from: String,
        /// The new request.
        to: String,
    },
    /// The requested capacity was larger, but the claim could not be grown.
    ExpansionNotAllowed {
        /// The claim's current request (kept).
        current: String,
        /// The capacity the spec asks for.
        requested: String,
        /// Why — the StorageClass's `allowVolumeExpansion`, or the apiserver's refusal.
        reason: String,
    },
    /// The requested capacity was smaller. A PVC cannot shrink, so the claim keeps
    /// its size.
    ShrinkRefused {
        /// The claim's current request (kept).
        current: String,
        /// The smaller capacity the spec asks for.
        requested: String,
    },
}

/// What [`ensure_cache_pvc`] found or made under the claim name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachePvcClaim {
    /// The owner's claim exists and can be mounted.
    Ensured(EnsuredCachePvc),
    /// A claim of that name exists and belongs to someone else
    /// ([`CachePvcOwner::is_foreign`]). It was neither changed nor adopted, and
    /// the run must not mount it.
    Foreign,
    /// The owner's claim exists but is on its way out: it is being deleted, or
    /// it is retired ([`CACHE_RETIRED_ANNOTATION`](super::CACHE_RETIRED_ANNOTATION)) and will be. A pod cannot
    /// start on a claim that is being deleted, so the run must not mount it.
    /// The next run after the deletion completes creates it again.
    Terminating,
    /// The owner can no longer delete a claim (a central owner that is gone,
    /// is being deleted, or has no cleanup finalizer yet). The claim was
    /// deleted, and the run must not mount it.
    Orphaned,
}

/// The owner's claim from [`ensure_cache_pvc`]: the claim to mount, the size
/// kopia's cache budgets must fit in, and what happened to the claim's size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsuredCachePvc {
    /// Name of the cache PVC.
    pub claim_name: String,
    /// The capacity cache budgets are resolved against: the SMALLEST of the
    /// requested capacity, the claim's request, and its bound capacity — so a
    /// pending or refused resize can never let kopia's budgets outgrow the volume.
    pub capacity: String,
    /// What was done about the claim's size.
    pub resize: CachePvcResize,
    /// Whether this call created the claim.
    pub created: bool,
}

/// Which way a cache PVC would have to change size to match the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResizeDirection {
    /// Already the requested size (or a size that cannot be compared).
    Same,
    /// The spec asks for more.
    Grow,
    /// The spec asks for less.
    Shrink,
}

/// Compare a claim's current storage request with the requested capacity.
/// Unparseable quantities compare as [`ResizeDirection::Same`] — never a resize on
/// a guess. Pure.
pub(crate) fn resize_direction(current: &str, requested: &str) -> ResizeDirection {
    use kube_quantity::ParsedQuantity;
    match (
        ParsedQuantity::try_from(current.trim()),
        ParsedQuantity::try_from(requested.trim()),
    ) {
        (Ok(c), Ok(r)) if r > c => ResizeDirection::Grow,
        (Ok(c), Ok(r)) if r < c => ResizeDirection::Shrink,
        _ => ResizeDirection::Same,
    }
}

/// A PVC's `spec.resources.requests.storage`, if set.
pub(crate) fn pvc_requested_storage(pvc: &PersistentVolumeClaim) -> Option<String> {
    pvc.spec
        .as_ref()?
        .resources
        .as_ref()?
        .requests
        .as_ref()?
        .get("storage")
        .map(|q| q.0.clone())
}

/// The capacity a cache PVC can actually hold right now for budget purposes: the
/// smallest of the `requested` spec capacity, the claim's request, and its bound
/// `status.capacity.storage`. Unparseable values are ignored. Pure.
pub(crate) fn effective_cache_capacity(requested: &str, pvc: &PersistentVolumeClaim) -> String {
    use kube_quantity::ParsedQuantity;
    let bound = pvc
        .status
        .as_ref()
        .and_then(|s| s.capacity.as_ref())
        .and_then(|c| c.get("storage"))
        .map(|q| q.0.clone());
    [
        Some(requested.to_string()),
        pvc_requested_storage(pvc),
        bound,
    ]
    .into_iter()
    .flatten()
    .filter_map(|q| ParsedQuantity::try_from(q.trim()).ok().map(|p| (p, q)))
    .min_by(|a, b| a.0.cmp(&b.0))
    .map_or_else(|| requested.to_string(), |(_, q)| q)
}

/// Ensure a controller-owned **persistent** kopia cache PVC named `name` exists in
/// `ns` (a warm cache reused across this owner's runs, ADR §3.1). Creates it
/// `ReadWriteOnce` at `capacity` with the optional `storage_class`, marked as
/// `owner`'s ([`CachePvcOwner`]) so it is deleted with it. Because it is
/// `ReadWriteOnce`, persistent cache assumes non-overlapping runs for the owner.
///
/// A claim of that name that belongs to someone else is left alone and reported
/// as [`CachePvcClaim::Foreign`]. The owner's own claim that is being deleted
/// is reported as [`CachePvcClaim::Terminating`]. A claim whose owner can no longer delete it is
/// deleted here and reported as [`CachePvcClaim::Orphaned`]
/// ([`CachePvcOwner::deletes_its_claims`]).
///
/// An existing claim is reconciled toward `capacity` grow-only (#613): a larger
/// capacity patches `spec.resources.requests.storage` when the claim's
/// StorageClass allows volume expansion; a smaller one is never applied. Either
/// refusal is returned in [`EnsuredCachePvc::resize`] for the caller to surface.
pub async fn ensure_cache_pvc(
    client: &kube::Client,
    ns: &str,
    name: &str,
    owner: &CachePvcOwner,
    capacity: &str,
    storage_class: Option<&str>,
) -> Result<CachePvcClaim> {
    let api: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), ns);
    let mut created = false;
    let (claim, resize) = match api.get_opt(name).await? {
        Some(existing) => {
            if owner.is_foreign(&existing.metadata) {
                return Ok(CachePvcClaim::Foreign);
            }
            if is_leaving(&existing.metadata) {
                return Ok(CachePvcClaim::Terminating);
            }
            match pvc_requested_storage(&existing) {
                None => (existing, CachePvcResize::Unchanged),
                Some(current) => match resize_direction(&current, capacity) {
                    ResizeDirection::Same => (existing, CachePvcResize::Unchanged),
                    ResizeDirection::Shrink => (
                        existing,
                        CachePvcResize::ShrinkRefused {
                            current,
                            requested: capacity.to_string(),
                        },
                    ),
                    ResizeDirection::Grow => {
                        let (resize, grown) =
                            grow_cache_pvc(client, &api, existing, &current, capacity).await?;
                        (grown, resize)
                    }
                },
            }
        }
        None => {
            let pvc = cache_pvc(ns, name, owner, capacity, storage_class);
            match api.create(&PostParams::default(), &pvc).await {
                Ok(claim) => {
                    created = true;
                    (claim, CachePvcResize::Unchanged)
                }
                // A concurrent reconcile won the create race: the PVC is there, reuse it.
                // The winner may have been created at a different (smaller) capacity —
                // the policy's capacity can change between two sibling runs — so re-read
                // it and size the budgets to what it actually holds (#707 review).
                Err(kube::Error::Api(e)) if e.code == 409 => match api.get_opt(name).await? {
                    Some(winner) if owner.is_foreign(&winner.metadata) => {
                        return Ok(CachePvcClaim::Foreign);
                    }
                    Some(winner) if is_leaving(&winner.metadata) => {
                        return Ok(CachePvcClaim::Terminating);
                    }
                    Some(winner) => (winner, CachePvcResize::Unchanged),
                    // The winner is already gone again. Mounting its name would
                    // leave the mover pod waiting on a claim that does not exist,
                    // so fail the pass: the next one creates the claim.
                    None => return Err(Error::Kube(kube::Error::Api(e))),
                },
                Err(e) => return Err(Error::Kube(e)),
            }
        }
    };
    if !owner.deletes_its_claims(client).await? {
        crate::io::delete_exact(&api, &claim.metadata).await?;
        return Ok(CachePvcClaim::Orphaned);
    }
    Ok(CachePvcClaim::Ensured(EnsuredCachePvc {
        claim_name: name.to_string(),
        capacity: effective_cache_capacity(capacity, &claim),
        resize,
        created,
    }))
}

/// Whether a StorageClass lets its PVCs be expanded (`allowVolumeExpansion: true`;
/// absent means no). Pure.
pub(crate) fn storage_class_allows_expansion(
    sc: &k8s_openapi::api::storage::v1::StorageClass,
) -> bool {
    sc.allow_volume_expansion == Some(true)
}

/// Grow an existing cache PVC to `capacity`, checking its StorageClass first.
/// Returns the outcome and the claim as it now stands. The patch carries the
/// UID of `pvc`, so it can only change the claim that was read: the API server
/// refuses it for a claim that replaced that one under the same name.
async fn grow_cache_pvc(
    client: &kube::Client,
    api: &Api<PersistentVolumeClaim>,
    pvc: PersistentVolumeClaim,
    current: &str,
    capacity: &str,
) -> Result<(CachePvcResize, PersistentVolumeClaim)> {
    use k8s_openapi::api::storage::v1::StorageClass;
    let refused = |reason: String| CachePvcResize::ExpansionNotAllowed {
        current: current.to_string(),
        requested: capacity.to_string(),
        reason,
    };
    if let Some(class) = pvc.spec.as_ref().and_then(|s| s.storage_class_name.clone()) {
        let classes: Api<StorageClass> = Api::all(client.clone());
        match classes.get_opt(&class).await {
            Ok(Some(sc)) if !storage_class_allows_expansion(&sc) => {
                return Ok((
                    refused(format!(
                        "its StorageClass `{class}` does not set `allowVolumeExpansion: true`"
                    )),
                    pvc,
                ));
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                return Ok((
                    refused(format!("its StorageClass `{class}` no longer exists")),
                    pvc,
                ));
            }
            // A namespace-scoped install cannot read StorageClasses (cluster-scoped):
            // try the patch and let the apiserver decide.
            Err(kube::Error::Api(e)) if e.code == 403 => {}
            Err(e) => return Err(Error::Kube(e)),
        }
    }
    let name = pvc.name_any();
    let patch = serde_json::json!({
        "metadata": { "uid": pvc.metadata.uid },
        "spec": { "resources": { "requests": { "storage": capacity } } }
    });
    match api
        .patch(
            &name,
            &kube::api::PatchParams::default(),
            &kube::api::Patch::Merge(&patch),
        )
        .await
    {
        Ok(grown) => Ok((
            CachePvcResize::Expanded {
                from: current.to_string(),
                to: capacity.to_string(),
            },
            grown,
        )),
        // The claim under this name is no longer the one that was read. Decide
        // again on the next reconcile, from the claim that is there then.
        Err(kube::Error::Api(e)) if refused_for_uid(&e) => Err(Error::Kube(kube::Error::Api(e))),
        // 403/422: the apiserver's own expansion admission refused it (e.g. a
        // StorageClass we could not read does not allow expansion).
        Err(kube::Error::Api(e)) if matches!(e.code, 403 | 422) => Ok((
            refused(format!("the API server refused: {}", e.message)),
            pvc,
        )),
        Err(e) => Err(Error::Kube(e)),
    }
}

/// Whether the API server refused a patch because the `metadata.uid` it carried
/// is not the UID of the stored object. Pure.
pub(crate) fn refused_for_uid(status: &kube::core::Status) -> bool {
    status.code == 422
        && status
            .details
            .as_ref()
            .is_some_and(|d| d.causes.iter().any(|c| c.field == "metadata.uid"))
}

/// The controller-owned persistent kopia cache PVC [`ensure_cache_pvc`] creates:
/// `ReadWriteOnce` at `capacity`, optional `storage_class`, marked as `owner`'s
/// (so it is deleted with it), labeled as a mover cache. Pure, for tests.
pub(crate) fn cache_pvc(
    ns: &str,
    name: &str,
    owner: &CachePvcOwner,
    capacity: &str,
    storage_class: Option<&str>,
) -> PersistentVolumeClaim {
    let mut metadata = ObjectMeta {
        name: Some(name.to_string()),
        namespace: Some(ns.to_string()),
        labels: Some(child_labels(&[(
            CACHE_PVC_COMPONENT_LABEL,
            CACHE_PVC_COMPONENT,
        )])),
        ..Default::default()
    };
    owner.mark(&mut metadata);
    PersistentVolumeClaim {
        metadata,
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".to_string()]),
            resources: Some(VolumeResourceRequirements {
                requests: Some(std::collections::BTreeMap::from([(
                    "storage".to_string(),
                    Quantity(capacity.to_string()),
                )])),
                limits: None,
            }),
            storage_class_name: storage_class.map(String::from),
            ..Default::default()
        }),
        ..Default::default()
    }
}
