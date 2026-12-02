//! Persistent kopia cache PVC ownership: the labels/annotations marking a cache
//! claim and the owner (namespaced or central) it belongs to.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::Api;
use kube::core::ObjectMeta;

use crate::error::Result;

/// Label key marking a controller-owned persistent kopia cache PVC.
pub const CACHE_PVC_COMPONENT_LABEL: &str = "kopiur.home-operations.com/component";
/// [`CACHE_PVC_COMPONENT_LABEL`] value of a persistent kopia cache PVC.
pub const CACHE_PVC_COMPONENT: &str = "mover-cache";

/// Annotation (RFC 3339 time) that RETIRES a persistent cache claim: the
/// controller decided to delete it, and no run may mount it from now on
/// ([`CachePvcClaim::Terminating`](super::CachePvcClaim::Terminating)).
///
/// It is the first step of deleting a claim that a mover may still want
/// (`crate::cache_sweep::retire_and_delete`): the claim is retired, kept for a
/// grace period, and deleted once no unfinished Job mounts it. Deleting it
/// directly can take it from under a pod that is not scheduled yet.
pub const CACHE_RETIRED_ANNOTATION: &str = "kopiur.home-operations.com/cache-retired-at";

/// Whether a claim carries [`CACHE_RETIRED_ANNOTATION`].
pub fn is_retired(meta: &ObjectMeta) -> bool {
    meta.annotations
        .as_ref()
        .is_some_and(|a| a.contains_key(CACHE_RETIRED_ANNOTATION))
}

/// Whether the owner's own claim must not be mounted because it is on its way
/// out: being deleted, or retired.
pub(super) fn is_leaving(meta: &ObjectMeta) -> bool {
    meta.deletion_timestamp.is_some() || is_retired(meta)
}

/// Annotation on a central `SnapshotPolicy` cache claim: the `ClusterRepository`
/// whose backups it serves. The periodic sweep deletes the claim once the policy
/// no longer backs up to that repository with a central persistent cache.
pub const CACHE_REPOSITORY_ANNOTATION: &str = "kopiur.home-operations.com/cache-repository";
/// Annotation on a central `SnapshotPolicy` cache claim of a policy with many
/// sources: the source PVC (in the policy's namespace) whose backups it serves.
/// The periodic sweep deletes the claim once that PVC is gone.
pub const CACHE_SOURCE_ANNOTATION: &str = "kopiur.home-operations.com/cache-source";

/// The kinds whose movers can run in the operator namespace
/// (`execution.mode: Central`) with a persistent cache claim there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CentralCacheOwnerKind {
    /// A `SnapshotPolicy`: the claim serves its backup runs to one repository.
    SnapshotPolicy {
        /// The `ClusterRepository` the claim's runs back up to.
        repository: String,
        /// The source PVC the claim's runs back up, for a policy with many
        /// sources (`pvcSelector`). Each source has its own mover, and the
        /// movers of one firing run at the same time, so they cannot share one
        /// `ReadWriteOnce` claim. `None` for a policy with a single source.
        source_pvc: Option<String>,
    },
    /// A `Restore`: the claim serves one of its mover Jobs.
    Restore,
}

impl CentralCacheOwnerKind {
    pub(crate) fn api_resource(&self) -> kube::core::ApiResource {
        use kube::core::ApiResource;
        match self {
            CentralCacheOwnerKind::SnapshotPolicy { .. } => {
                ApiResource::erase::<kopiur_api::SnapshotPolicy>(&())
            }
            CentralCacheOwnerKind::Restore => ApiResource::erase::<kopiur_api::Restore>(&()),
        }
    }

    /// The finalizer whose body deletes this kind's central claims.
    pub(crate) fn cleanup_finalizer(&self) -> &'static str {
        match self {
            CentralCacheOwnerKind::SnapshotPolicy { .. } => crate::consts::POLICY_CLEANUP_FINALIZER,
            CentralCacheOwnerKind::Restore => kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER,
        }
    }
}

/// Who a persistent cache PVC belongs to: how the claim is marked when it is
/// created, and how a claim found under its name is recognized.
#[derive(Debug, Clone, PartialEq)]
pub enum CachePvcOwner {
    /// An object the claim can carry an owner reference to (one in the claim's
    /// own namespace, or a `ClusterRepository`). The garbage collector deletes
    /// the claim with it.
    Reference(OwnerReference),
    /// An object whose movers run in the operator namespace
    /// (`execution.mode: Central`). An owner must share its dependent's
    /// namespace, so the claim carries the owner's UID label instead, and the
    /// owner's finalizer deletes it.
    Central {
        /// What the owner is.
        kind: CentralCacheOwnerKind,
        /// The owner's namespace.
        namespace: String,
        /// The owner's name.
        name: String,
        /// The owner's UID.
        uid: String,
    },
}

impl CachePvcOwner {
    /// Mark `meta` as this owner's claim.
    pub(super) fn mark(&self, meta: &mut ObjectMeta) {
        match self {
            CachePvcOwner::Reference(owner) => meta.owner_references = Some(vec![owner.clone()]),
            CachePvcOwner::Central {
                kind:
                    CentralCacheOwnerKind::SnapshotPolicy {
                        repository,
                        source_pvc,
                    },
                namespace,
                name,
                uid,
            } => {
                crate::io::mark_central_policy(meta, namespace, name, uid);
                let annotations = meta.annotations.get_or_insert_with(BTreeMap::new);
                annotations.insert(CACHE_REPOSITORY_ANNOTATION.to_string(), repository.clone());
                if let Some(source) = source_pvc {
                    annotations.insert(CACHE_SOURCE_ANNOTATION.to_string(), source.clone());
                }
            }
            CachePvcOwner::Central {
                kind: CentralCacheOwnerKind::Restore,
                namespace,
                name,
                uid,
            } => crate::io::mark_central_restore(meta, namespace, name, uid),
        }
    }

    /// Whether a claim found under this owner's claim name belongs to someone
    /// else. Central and in-namespace claims share the operator namespace, so the
    /// check runs both ways (as [`crate::io::MoverSite::is_foreign`] does): a central
    /// owner owns only a claim labelled with its UID, and an in-namespace owner
    /// owns no claim that carries a central mark.
    pub(super) fn is_foreign(&self, meta: &ObjectMeta) -> bool {
        match self {
            CachePvcOwner::Reference(_) => crate::io::has_central_mark(meta),
            CachePvcOwner::Central {
                kind: CentralCacheOwnerKind::SnapshotPolicy { .. },
                uid,
                ..
            } => !crate::io::is_policys(meta, uid),
            CachePvcOwner::Central {
                kind: CentralCacheOwnerKind::Restore,
                uid,
                ..
            } => !crate::io::is_restores(meta, uid),
        }
    }

    /// Whether a claim that exists now is certain to be deleted with this owner.
    ///
    /// An owner-referenced claim always is: the garbage collector also deletes
    /// a dependent whose owner is already gone. A central owner's claim is
    /// deleted by nothing but the owner's finalizer, which lists the claims
    /// once the owner is being deleted. So this reads the owner from the API
    /// server (never a cache), and the caller asks AFTER the claim exists: an
    /// owner seen live here had not started that list, and the list finds the
    /// claim.
    pub(super) async fn deletes_its_claims(&self, client: &kube::Client) -> Result<bool> {
        match self {
            CachePvcOwner::Reference(_) => Ok(true),
            CachePvcOwner::Central {
                kind,
                namespace,
                name,
                uid,
            } => {
                let owners: Api<kube::core::DynamicObject> =
                    Api::namespaced_with(client.clone(), namespace, &kind.api_resource());
                Ok(owners.get_opt(name).await?.is_some_and(|owner| {
                    central_owner_reaps(&owner.metadata, uid, kind.cleanup_finalizer())
                }))
            }
        }
    }

    /// The object that Events about a claim in `claim_ns` are reported on.
    pub fn event_ref(&self, claim_ns: &str) -> k8s_openapi::api::core::v1::ObjectReference {
        use k8s_openapi::api::core::v1::ObjectReference;
        match self {
            CachePvcOwner::Reference(owner) => ObjectReference {
                api_version: Some(owner.api_version.clone()),
                kind: Some(owner.kind.clone()),
                name: Some(owner.name.clone()),
                uid: Some(owner.uid.clone()),
                // A ClusterRepository is cluster-scoped; every other owner
                // lives beside its claim.
                namespace: (owner.kind != "ClusterRepository").then(|| claim_ns.to_string()),
                ..Default::default()
            },
            CachePvcOwner::Central {
                kind,
                namespace,
                name,
                uid,
            } => {
                let resource = kind.api_resource();
                ObjectReference {
                    api_version: Some(resource.api_version),
                    kind: Some(resource.kind),
                    name: Some(name.clone()),
                    uid: Some(uid.clone()),
                    namespace: Some(namespace.clone()),
                    ..Default::default()
                }
            }
        }
    }

    /// How the claim's owner gets the claim re-created (at a new size, say), as
    /// the clause an Event's `Fix:` uses. An in-namespace owner's author can
    /// delete the PVC. A central claim is in the operator namespace, where a
    /// tenant has no rights, so the fix must be something the tenant can do.
    pub fn recreate_hint(&self) -> String {
        match self {
            CachePvcOwner::Reference(_) => {
                "delete the PVC so the next run recreates it".to_string()
            }
            CachePvcOwner::Central {
                kind: CentralCacheOwnerKind::SnapshotPolicy { .. },
                ..
            } => format!(
                "set the annotation `{}` on the SnapshotPolicy to a new value (the current \
                 time, for example) so Kopiur deletes the PVC and the next run recreates it",
                kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION
            ),
            CachePvcOwner::Central {
                kind: CentralCacheOwnerKind::Restore,
                ..
            } => "ask an administrator of the operator namespace to delete the PVC so the \
                  next run recreates it"
                .to_string(),
        }
    }

    /// How an Event names the claim `claim_ns/claim`: with its namespace when
    /// that is not the namespace of the object the Event is reported on.
    pub fn claim_label(&self, claim_ns: &str, claim: &str) -> String {
        match self {
            CachePvcOwner::Reference(_) => claim.to_string(),
            CachePvcOwner::Central { .. } => format!("{claim_ns}/{claim}"),
        }
    }
}

/// Whether the central owner described by `meta` is the one with UID `uid`, and
/// its finalizer is still due to delete its central claims: it carries
/// `cleanup_finalizer` and is not being deleted. Pure.
pub(crate) fn central_owner_reaps(meta: &ObjectMeta, uid: &str, cleanup_finalizer: &str) -> bool {
    meta.uid.as_deref() == Some(uid)
        && meta.deletion_timestamp.is_none()
        && meta
            .finalizers
            .iter()
            .flatten()
            .any(|f| f == cleanup_finalizer)
}
