//! The backup cache volume: which claim (if any) a run mounts its kopia cache
//! on, and the effective cache spec it is sized from.

use kube::ResourceExt;

use kopiur_api::common::RepositoryRef;
use kopiur_api::{Snapshot, SnapshotPolicy};

use crate::error::Result;
use crate::io;

/// The **policy-owned** slice of the effective cache config: the repository's
/// `moverDefaults.cache` overlaid by the `SnapshotPolicy`'s `mover.cache`, and
/// nothing else.
///
/// Deliberately takes the `SnapshotPolicy` and NOT the `Snapshot`. Two things about a
/// backup's cache must stay policy-owned, and this function is what makes that
/// structural rather than a comment someone can delete:
///
/// 1. The cache **mode**. `mode: Persistent` means "mint/reuse the PVC named after
///    this policy"; letting a per-run value pick the mode would let one ad-hoc
///    Snapshot create — or coerce away from — shared storage.
/// 2. The **persistent PVC's own spec** (`capacity`/`storageClassName`). The claim is
///    named per-POLICY (`kopiur_api::expand::cache_pvc_name(&config.name_any(), …)`)
///    and is shared by every child `Snapshot` of that policy, so honoring a per-run
///    size or class there would resize/re-class storage its siblings depend on (#464).
///
/// The absent parameter is the guarantee: a future caller cannot thread the per-run
/// layer into either decision by accident, because there is nowhere to put it.
///
/// Everything else about the cache IS run-scoped and does take the per-run layer — the
/// kopia budgets (`build.rs`'s `cache_tuning`) and, via [`cache_volume_spec`], the size
/// and class of an **ephemeral** cache volume, which lives and dies with this one Job.
pub(super) fn policy_cache_spec(
    repo: &io::ResolvedRepository,
    config: &SnapshotPolicy,
) -> Option<kopiur_api::common::CacheDefaults> {
    crate::cache::effective_cache(
        repo,
        config.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
    )
}

/// A backup's persistent cache claim: where it lives, what it is called, and
/// whose it is.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BackupCacheClaim {
    /// The namespace of the claim, which is the namespace the mover runs in.
    pub(super) namespace: String,
    /// The claim's name.
    pub(super) name: String,
    /// The `SnapshotPolicy`, as the owner of a claim in that namespace.
    pub(super) owner: io::CachePvcOwner,
}

/// The persistent cache claim a run of `config` at `site` mounts when its cache
/// is `mode: Persistent`. The claim always lives beside the mover, because a pod
/// can only mount a PVC of its own namespace:
///
/// - **In-namespace**: `kopiur-cache-<policy>` in the policy's namespace, owner-
///   referenced to the policy. A pinned child of a MULTI-repo policy gets a
///   per-repository claim (`kopiur-cache-<policy>-<rslug>-<h6>`,
///   `kopiur_api::expand::cache_pvc_name`): the kopia cache is repository-specific
///   state, so N fan-out children sharing one PVC would poison each other's
///   cache. Single-repo children keep the legacy name byte-identical.
/// - **Central**: [`io::central_cache_pvc_name`] in the operator namespace, marked
///   with the policy's UID and deleted by the policy's finalizer. One claim for
///   each repository, and for a policy with many sources (`spec.source` is set
///   on the run) one for each source PVC: the movers of one firing run at the
///   same time, each possibly on its own node, and cannot share one
///   `ReadWriteOnce` claim. In-namespace such a policy keeps its one historical
///   claim.
///
/// `None` for a central run of a policy that is being deleted: its finalizer
/// deletes the policy's central claims, so such a run gets a per-run volume.
/// This reads a cached policy and only saves the work. What keeps a claim from
/// outliving its policy is the live check in [`io::ensure_cache_pvc`].
pub(super) fn backup_cache_claim(
    site: &io::MoverSite,
    config: &SnapshotPolicy,
    backup: &Snapshot,
    namespace: &str,
    repo: &RepositoryRef,
) -> Result<Option<BackupCacheClaim>> {
    let policy = io::owner_ref_for(config, "SnapshotPolicy")?;
    let policy_ns = config.namespace().unwrap_or_else(|| namespace.to_string());
    Ok(match site {
        io::MoverSite::InNamespace => Some(BackupCacheClaim {
            namespace: namespace.to_string(),
            name: kopiur_api::expand::cache_pvc_name(
                &policy.name,
                &policy_ns,
                kopiur_api::is_multi_repo(&config.spec)
                    .then_some(backup.spec.repository.as_ref())
                    .flatten(),
            ),
            owner: io::CachePvcOwner::Reference(policy),
        }),
        io::MoverSite::Central(_) if config.metadata.deletion_timestamp.is_some() => None,
        io::MoverSite::Central(central) => {
            // Exhaustive over the target (no `_ =>`): a new kind of source must
            // decide how its movers are told apart.
            let source_pvc = backup.spec.source.as_ref().map(|s| match &s.target {
                kopiur_api::snapshot::SnapshotSourceTarget::Pvc(pvc) => pvc.name.clone(),
            });
            let repo_key = kopiur_api::common::repo_key(repo, &policy_ns);
            let key = match &source_pvc {
                Some(pvc) => format!("{repo_key}/pvc/{pvc}"),
                None => repo_key,
            };
            Some(BackupCacheClaim {
                namespace: central.namespace.clone(),
                name: io::central_cache_pvc_name(&policy.name, &policy.uid, &key),
                owner: io::CachePvcOwner::Central {
                    kind: io::CentralCacheOwnerKind::SnapshotPolicy {
                        repository: repo.name.clone(),
                        source_pvc,
                    },
                    namespace: policy_ns,
                    name: policy.name,
                    uid: policy.uid,
                },
            })
        }
    })
}

/// The cache config governing this run's cache **volume**, splitting the decision by
/// who owns what (#464):
///
/// - The **mode** comes from [`policy_cache_spec`] alone, defaulting to `Ephemeral`.
/// - `Persistent` → the policy's spec, verbatim. The per-run layer never reaches
///   `ensure_cache_pvc`, so an ad-hoc Snapshot cannot resize or re-class the
///   policy-named, sibling-shared PVC.
/// - `Ephemeral` → the MERGED `capacity`/`storageClassName` (policy ⊂ snapshot), with
///   `mode` pinned back to `Ephemeral`. A generic ephemeral volume is bound to this
///   Job's pod and auto-GC'd with it, so there is no shared state for a per-run size or
///   class to corrupt — and a per-run `capacity` against a policy that set none
///   correctly upgrades the run off an `emptyDir` instead of being silently dropped.
///   Re-pinning `mode` is what stops a per-run `mode: Persistent` from minting the
///   shared PVC through this path.
///
/// Pure, so the whole split is unit-testable; the async provisioning in
/// [`crate::cache::resolve_cache_volume`] is thin IO over it, deciding nothing this
/// function has not already decided.
pub(super) fn cache_volume_spec(
    repo: &io::ResolvedRepository,
    config: &SnapshotPolicy,
    run_mover: Option<&kopiur_api::common::MoverSpec>,
) -> Option<kopiur_api::common::CacheDefaults> {
    use kopiur_api::common::{CacheDefaults, CacheVolumeMode};
    let policy = policy_cache_spec(repo, config);
    // Exhaustive over the mode (no `_ =>`): a new provisioning mode must decide here
    // whether it is shared — and therefore policy-owned — or per-run.
    match policy
        .as_ref()
        .map(CacheDefaults::effective_mode)
        .unwrap_or_default()
    {
        CacheVolumeMode::Persistent => policy,
        CacheVolumeMode::Ephemeral => {
            crate::cache::effective_cache(repo, run_mover.and_then(|m| m.cache.as_ref())).map(|c| {
                CacheDefaults {
                    mode: Some(CacheVolumeMode::Ephemeral),
                    ..c
                }
            })
        }
    }
}
