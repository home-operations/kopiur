//! Discovery of the PVCs claiming a populator `Restore` and of the PVs this
//! restore already rebound to them.

use super::*;

/// Everything ONE namespaced `PersistentVolumeClaim` LIST tells the populator
/// path — the claimants to drive, and the prime PVCs this `Restore` already
/// owns.
///
/// Both come from the same LIST on purpose: the unfiltered namespaced LIST is
/// the populator path's per-pass cost, and the "is this settled claim's prime
/// really gone?" check (which gates the cheap 600 s heartbeat) would otherwise
/// be one GET per claim on top of it.
pub(super) struct Claimants {
    /// Every PVC whose `dataSourceRef` claims this `Restore`, in NAME order —
    /// the order claims are driven in, so a `maxConcurrentJobs`-capped
    /// repository admits them deterministically.
    pub(super) consumers: Vec<k8s_openapi::api::core::v1::PersistentVolumeClaim>,
    /// Names of the LIVE (not terminating) prime PVCs this `Restore` owns.
    pub(super) primes: std::collections::BTreeSet<String>,
}

impl Claimants {
    /// Whether `prime-<uid>` is still standing for this claim.
    pub(super) fn prime_live(&self, uid: &str) -> bool {
        self.primes.contains(&prime_pvc_name(uid))
    }
}

/// LIST the namespace once and split it into the PVCs claiming this `Restore`
/// ([`pvc_claims_restore`]) and the prime PVCs it owns (labelled
/// `op=restore-populate` AND owned by this very `Restore`, so a sibling
/// populator's primes in the same namespace are never mistaken for ours).
///
/// Replaces the pre-#443 `claiming_pvc`, which `.find()`-ed the FIRST claimant
/// and left claimants 2..N `Pending` forever while the `Restore` reported
/// `Completed`.
pub(super) async fn claiming_pvcs(
    ctx: &Context,
    namespace: &str,
    name: &str,
    restore_uid: Option<&str>,
) -> Result<Claimants> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    let items = pvc_api.list(&kube::api::ListParams::default()).await?.items;
    let mut consumers = Vec::new();
    let mut primes = std::collections::BTreeSet::new();
    for pvc in items {
        if pvc_claims_restore(&pvc, name) {
            consumers.push(pvc);
            continue;
        }
        let ours = pvc.metadata.deletion_timestamp.is_none()
            && pvc.metadata.labels.as_ref().is_some_and(|l| {
                l.get(crate::consts::OP_LABEL).map(String::as_str)
                    == Some(crate::consts::OP_RESTORE_POPULATE)
            })
            && pvc.metadata.owner_references.as_ref().is_some_and(|refs| {
                refs.iter()
                    .any(|r| r.kind == "Restore" && Some(r.uid.as_str()) == restore_uid)
            });
        if ours {
            primes.insert(pvc.name_any());
        }
    }
    consumers.sort_by_key(ResourceExt::name_any);
    Ok(Claimants { consumers, primes })
}

/// Every `PersistentVolume` our populator earmarked, indexed by the uid of the
/// claim its `claimRef` targets — [`our_rebound_pv`]'s per-claim predicate,
/// evaluated ONCE per pass over ONE cluster-wide LIST.
///
/// The uid index is what keeps the fan-out affordable: the pre-#443 code ran a
/// full, unfiltered `PersistentVolume` LIST per claim, so N claimants meant N
/// cluster-wide LISTs on every 5 s handshake requeue.
///
/// The uid match is load-bearing for the same reason it is in the single-claim
/// path: `claimRef` pins a specific PVC INSTANCE, so a PV left annotated from a
/// previous claim of the same name must not read as an outstanding rebind of
/// the current one.
pub(super) async fn our_rebound_pvs(
    ctx: &Context,
    namespace: &str,
) -> Result<std::collections::BTreeMap<String, String>> {
    use k8s_openapi::api::core::v1::PersistentVolume;
    let pv_api: Api<PersistentVolume> = Api::all(ctx.client.clone());
    let mut by_uid = std::collections::BTreeMap::new();
    for pv in pv_api.list(&kube::api::ListParams::default()).await?.items {
        let annotated = pv
            .metadata
            .annotations
            .as_ref()
            .is_some_and(|a| a.contains_key(PRIME_ORIGINAL_RECLAIM_ANNOTATION));
        if !annotated {
            continue;
        }
        let uid = pv
            .spec
            .as_ref()
            .and_then(|s| s.claim_ref.as_ref())
            .filter(|cr| cr.namespace.as_deref() == Some(namespace))
            .and_then(|cr| cr.uid.clone());
        if let Some(uid) = uid {
            by_uid.insert(uid, pv.name_any());
        }
    }
    Ok(by_uid)
}
