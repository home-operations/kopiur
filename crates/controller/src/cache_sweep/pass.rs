//! The periodic sweep pass: list the central claims, read each owner's state,
//! and apply the verdict.

use crate::error::Result;
use crate::io::{
    self, CACHE_PVC_COMPONENT, CACHE_PVC_COMPONENT_LABEL, CACHE_REPOSITORY_ANNOTATION,
    CACHE_SOURCE_ANNOTATION,
};
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kopiur_api::{ClusterRepository, SnapshotPolicy};
use kube::api::ListParams;
use kube::core::DynamicObject;
use kube::{Api, ResourceExt};
use std::collections::HashSet;

use super::{
    ClaimOwner, ClaimOwnerKind, OwnerState, PolicyUse, Verdict, claim_owner, claim_verdict,
    delete_claim, in_namespace_predecessor, is_in_namespace_cache_of, policy_selects, policy_use,
    retire_and_delete,
};

/// What one pass deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheSweepOutcome {
    /// Central claims deleted.
    pub central: usize,
    /// In-namespace predecessors deleted.
    pub predecessors: usize,
    /// Retired claims deleted, in any namespace: the last step for a claim
    /// that an earlier pass or a cache reset retired.
    pub retired: usize,
}

/// Read the state of `owner` for the claim `claim`, from the API server.
async fn owner_state(
    client: &kube::Client,
    claim: &PersistentVolumeClaim,
    owner: &ClaimOwner,
) -> Result<(OwnerState, Option<SnapshotPolicy>)> {
    let live = |meta: &kube::core::ObjectMeta| -> Option<OwnerState> {
        if meta.uid.as_deref() != Some(owner.uid.as_str()) {
            return Some(OwnerState::Gone);
        }
        meta.deletion_timestamp
            .is_some()
            .then_some(OwnerState::Terminating)
    };
    match owner.kind {
        ClaimOwnerKind::Restore => {
            let restores: Api<DynamicObject> = Api::namespaced_with(
                client.clone(),
                &owner.namespace,
                &io::CentralCacheOwnerKind::Restore.api_resource(),
            );
            Ok(match restores.get_opt(&owner.name).await? {
                None => (OwnerState::Gone, None),
                Some(restore) => (
                    live(&restore.metadata).unwrap_or(OwnerState::LiveRestore),
                    None,
                ),
            })
        }
        ClaimOwnerKind::SnapshotPolicy => {
            let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), &owner.namespace);
            let Some(policy) = policies.get_opt(&owner.name).await? else {
                return Ok((OwnerState::Gone, None));
            };
            if let Some(state) = live(&policy.metadata) {
                return Ok((state, None));
            }
            let annotations = claim.annotations();
            let repository = annotations.get(CACHE_REPOSITORY_ANNOTATION);
            let repo = match repository {
                Some(name) => {
                    let repos: Api<ClusterRepository> = Api::all(client.clone());
                    repos.get_opt(name).await?
                }
                None => None,
            };
            let source_selected = match annotations.get(CACHE_SOURCE_ANNOTATION) {
                Some(source) => {
                    let pvcs: Api<PersistentVolumeClaim> =
                        Api::namespaced(client.clone(), &owner.namespace);
                    Some(
                        pvcs.get_opt(source)
                            .await?
                            .is_some_and(|pvc| policy_selects(&policy, &pvc)),
                    )
                }
                None => None,
            };
            let state = OwnerState::LivePolicy(policy_use(
                &policy,
                repository.map(String::as_str),
                repo.as_ref(),
                source_selected,
            ));
            Ok((state, Some(policy)))
        }
    }
}

/// One pass over the central cache claims in `central_ns`. A claim that
/// cannot be judged or deleted is logged and skipped (degrade, do not crash).
pub async fn run_cache_sweep(
    client: &kube::Client,
    central_ns: &str,
    min_age_secs: i64,
) -> Result<CacheSweepOutcome> {
    let central: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), central_ns);
    let caches = ListParams::default().labels(&format!(
        "{CACHE_PVC_COMPONENT_LABEL}={CACHE_PVC_COMPONENT}"
    ));
    let pass = Pass {
        client,
        central: &central,
        min_age_secs,
        now: chrono::Utc::now().timestamp(),
    };
    let mut outcome = CacheSweepOutcome::default();
    let mut predecessors_seen: HashSet<(String, String)> = HashSet::new();
    for claim in central.list(&caches).await?.items {
        let Some(owner) = claim_owner(&claim) else {
            continue;
        };
        // A retired claim was already judged. `drain_retired` finishes it.
        if claim.metadata.deletion_timestamp.is_some() || io::is_retired(&claim.metadata) {
            continue;
        }
        match pass
            .sweep_claim(&claim, &owner, &mut predecessors_seen)
            .await
        {
            Ok(swept) => {
                outcome.central += swept.central;
                outcome.predecessors += swept.predecessors;
            }
            Err(e) => {
                tracing::warn!(claim = %claim.name_any(), namespace = %central_ns, error = %e,
                    "could not sweep a central cache PVC (skipped)");
            }
        }
    }
    outcome.retired = pass.drain_retired().await?;
    Ok(outcome)
}

/// What every claim of one pass is judged against.
struct Pass<'a> {
    client: &'a kube::Client,
    /// The claims of the operator namespace.
    central: &'a Api<PersistentVolumeClaim>,
    min_age_secs: i64,
    /// The decision clock (unix seconds).
    now: i64,
}

impl Pass<'_> {
    /// Finish the deletion of EVERY retired cache claim, in every namespace: a
    /// central claim or a predecessor that an earlier pass retired, and the
    /// claims of a cache reset. A retired claim is never mounted again, so one
    /// that is left behind keeps every later run of its owner on a per-run
    /// volume.
    ///
    /// The drain reads nothing but the mark. It does not depend on what
    /// retired the claim still being true (the repository can have left
    /// `Central` since), nor on where the claim is: an owner-referenced claim
    /// of a policy that lives in the operator namespace carries no central
    /// mark, so the loop over the central claims never judges it. Returns the
    /// deletes accepted.
    async fn drain_retired(&self) -> Result<usize> {
        let all: Api<PersistentVolumeClaim> = Api::all(self.client.clone());
        let caches = ListParams::default().labels(&format!(
            "{CACHE_PVC_COMPONENT_LABEL}={CACHE_PVC_COMPONENT}"
        ));
        let retired: Vec<_> = all
            .list(&caches)
            .await?
            .items
            .into_iter()
            .filter(|pvc| {
                io::is_retired(&pvc.metadata) && pvc.metadata.deletion_timestamp.is_none()
            })
            .map(|pvc| {
                let api =
                    Api::namespaced(self.client.clone(), &pvc.namespace().unwrap_or_default());
                (api, pvc)
            })
            .collect();
        Ok(retire_and_delete(self.client, &retired, self.now)
            .await?
            .deleted)
    }

    /// Judge one central claim, and delete it or the predecessor it replaced.
    async fn sweep_claim(
        &self,
        claim: &PersistentVolumeClaim,
        owner: &ClaimOwner,
        predecessors_seen: &mut HashSet<(String, String)>,
    ) -> Result<CacheSweepOutcome> {
        let (state, policy) = owner_state(self.client, claim, owner).await?;
        let age = claim
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|t| self.now - t.0.as_second());
        let mut swept = CacheSweepOutcome::default();
        if let Verdict::Delete(reason) = claim_verdict(age, self.min_age_secs, state)
            && self.delete_central(claim, state).await?
        {
            swept.central = 1;
            tracing::info!(claim = %claim.name_any(),
                owner = %format!("{}/{}", owner.namespace, owner.name), reason,
                "deleted a central cache PVC");
        }
        // A policy that keeps its cache centrally for a repository can never
        // mount the claim it used beside itself for that repository again.
        if let (OwnerState::LivePolicy(PolicyUse::InUse), Some(policy)) = (state, policy)
            && self
                .delete_predecessor(claim, owner, &policy, predecessors_seen)
                .await?
        {
            swept.predecessors = 1;
        }
        Ok(swept)
    }

    /// Delete a central claim that got a `Delete` verdict. A claim of a live
    /// policy can still have a mover, so it goes through [`retire_and_delete`],
    /// which retires it now. [`Pass::drain_retired`] deletes it on a later pass. A claim whose owner is gone has no
    /// runs left: the finalizer of a `Snapshot` deletes its central Job.
    /// `true` when a delete was accepted.
    async fn delete_central(
        &self,
        claim: &PersistentVolumeClaim,
        state: OwnerState,
    ) -> Result<bool> {
        match state {
            OwnerState::LivePolicy(_) | OwnerState::Terminating | OwnerState::LiveRestore => {
                let claims = [(self.central.clone(), claim.clone())];
                Ok(retire_and_delete(self.client, &claims, self.now)
                    .await?
                    .deleted
                    > 0)
            }
            OwnerState::Gone => delete_claim(self.central, claim).await,
        }
    }

    /// Delete the claim `policy` used beside itself for the repository of
    /// `claim`, if it is still there. `true` when a delete was accepted.
    async fn delete_predecessor(
        &self,
        claim: &PersistentVolumeClaim,
        owner: &ClaimOwner,
        policy: &SnapshotPolicy,
        predecessors_seen: &mut HashSet<(String, String)>,
    ) -> Result<bool> {
        let Some(predecessor) = claim
            .annotations()
            .get(CACHE_REPOSITORY_ANNOTATION)
            .and_then(|repository| in_namespace_predecessor(policy, repository))
        else {
            return Ok(false);
        };
        // The claims of a many-source policy all name the same predecessor.
        if !predecessors_seen.insert((owner.namespace.clone(), predecessor.clone())) {
            return Ok(false);
        }
        let beside: Api<PersistentVolumeClaim> =
            Api::namespaced(self.client.clone(), &owner.namespace);
        // A run that began beside the policy before the repository went
        // central may still mount it, hence retire-then-delete. This pass
        // retires it, and [`Pass::drain_retired`] deletes it on a later one.
        let deleted = match beside.get_opt(&predecessor).await? {
            Some(pvc)
                if pvc.metadata.deletion_timestamp.is_none()
                    && is_in_namespace_cache_of(&pvc, &owner.uid) =>
            {
                retire_and_delete(self.client, &[(beside.clone(), pvc)], self.now)
                    .await?
                    .deleted
                    > 0
            }
            Some(_) | None => false,
        };
        if deleted {
            tracing::info!(claim = %predecessor, namespace = %owner.namespace,
                "deleted a cache PVC that central execution replaced");
        }
        Ok(deleted)
    }
}
