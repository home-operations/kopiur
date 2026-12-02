//! The **pure**, conservative claim verdict: who owns a central cache claim,
//! whether a live `SnapshotPolicy` still uses it, and whether it is an
//! in-namespace predecessor.

use crate::io::{
    CACHE_PVC_COMPONENT, CACHE_PVC_COMPONENT_LABEL, CENTRAL_POLICY_ANNOTATION,
    CENTRAL_POLICY_UID_LABEL, CENTRAL_RESTORE_ANNOTATION, CENTRAL_RESTORE_UID_LABEL,
};
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kopiur_api::common::{CacheDefaults, CacheVolumeMode, RepositoryKind};
use kopiur_api::{ClusterRepository, ExecutionMode, SnapshotPolicy};
use kube::ResourceExt;

/// The kind of object a central cache claim names as its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimOwnerKind {
    /// Marked with [`CENTRAL_POLICY_UID_LABEL`].
    SnapshotPolicy,
    /// Marked with [`CENTRAL_RESTORE_UID_LABEL`].
    Restore,
}

/// The owner a central cache claim names, read off its marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimOwner {
    /// What the owner is.
    pub kind: ClaimOwnerKind,
    /// The owner's namespace.
    pub namespace: String,
    /// The owner's name.
    pub name: String,
    /// The owner's UID.
    pub uid: String,
}

/// The owner `claim` names, or `None` when it is not a central cache claim (an
/// owner-referenced cache of a `ClusterRepository` lives in the operator
/// namespace too) or its marks are incomplete. Pure.
pub fn claim_owner(claim: &PersistentVolumeClaim) -> Option<ClaimOwner> {
    let (labels, annotations) = (claim.labels(), claim.annotations());
    let (kind, uid, owner) = if let Some(uid) = labels.get(CENTRAL_POLICY_UID_LABEL) {
        (
            ClaimOwnerKind::SnapshotPolicy,
            uid,
            annotations.get(CENTRAL_POLICY_ANNOTATION)?,
        )
    } else {
        (
            ClaimOwnerKind::Restore,
            labels.get(CENTRAL_RESTORE_UID_LABEL)?,
            annotations.get(CENTRAL_RESTORE_ANNOTATION)?,
        )
    };
    let (namespace, name) = owner.split_once('/')?;
    Some(ClaimOwner {
        kind,
        namespace: namespace.to_string(),
        name: name.to_string(),
        uid: uid.clone(),
    })
}

/// What the pass found out about a claim's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerState {
    /// No object of that namespace and name, or one with another UID.
    Gone,
    /// The owner is being deleted. Its finalizer deletes its claims.
    Terminating,
    /// A live `Restore`. Its claims stay until it is deleted.
    LiveRestore,
    /// A live `SnapshotPolicy`, and whether it still uses this claim.
    LivePolicy(PolicyUse),
}

/// Whether a live `SnapshotPolicy` still uses one of its central cache claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyUse {
    /// The policy still backs up to the claim's repository with a central
    /// persistent cache, and the claim's source PVC (if it names one) exists.
    InUse,
    /// The policy no longer names the claim's repository.
    RepositoryDropped,
    /// The claim's repository no longer runs movers centrally.
    NotCentral,
    /// The policy's effective cache for that repository is not a sized
    /// `mode: Persistent` one.
    NotPersistent,
    /// The source PVC a per-source claim serves no longer exists, or no
    /// `pvcSelector` source of the policy selects it any more.
    SourceNotSelected,
    /// Something needed for the decision could not be read (the claim names no
    /// repository, or the repository does not exist right now).
    Unknown,
}

/// What to do with a central cache claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Leave it.
    Keep,
    /// Delete it, for this reason (logged).
    Delete(&'static str),
}

/// Decide what to do with a central cache claim of age `age_secs` (`None` when
/// it carries no creation timestamp) whose owner is in `state`. Pure, and
/// exhaustive (no `_ =>`): a new state must decide here.
///
/// `min_age_secs` is the sweep's configured minimum age, with no floor of its
/// own on top. It only damps the pass against a spec that is still being
/// edited. What keeps a claim from being taken from under a mover is
/// [`retire_and_delete`](super::retire_and_delete), whatever the age, and the owner is read from the API
/// server, never from a cache.
pub fn claim_verdict(age_secs: Option<i64>, min_age_secs: i64, state: OwnerState) -> Verdict {
    let old_enough = age_secs.is_some_and(|age| age >= min_age_secs);
    if !old_enough {
        return Verdict::Keep;
    }
    match state {
        OwnerState::Gone => Verdict::Delete("its owner no longer exists"),
        OwnerState::Terminating | OwnerState::LiveRestore => Verdict::Keep,
        OwnerState::LivePolicy(policy_use) => match policy_use {
            PolicyUse::InUse | PolicyUse::Unknown => Verdict::Keep,
            PolicyUse::RepositoryDropped => {
                Verdict::Delete("its SnapshotPolicy no longer backs up to its repository")
            }
            PolicyUse::NotCentral => {
                Verdict::Delete("its repository no longer sets `execution.mode: Central`")
            }
            PolicyUse::NotPersistent => {
                Verdict::Delete("its SnapshotPolicy no longer has a sized `mode: Persistent` cache")
            }
            PolicyUse::SourceNotSelected => {
                Verdict::Delete("its SnapshotPolicy no longer selects the source PVC it serves")
            }
        },
    }
}

/// Whether `policy` still uses a central persistent cache for the
/// `ClusterRepository` named `repository`. `repo` is that repository as it is
/// now (`None` when it does not exist), and `source_selected` is whether the
/// claim's source PVC exists and the policy still selects it
/// ([`policy_selects`]; `None` for a claim that names no source). Pure.
pub fn policy_use(
    policy: &SnapshotPolicy,
    repository: Option<&str>,
    repo: Option<&ClusterRepository>,
    source_selected: Option<bool>,
) -> PolicyUse {
    let Some(repository) = repository else {
        return PolicyUse::Unknown;
    };
    let targets: &[kopiur_api::common::RepositoryRef] =
        match kopiur_api::policy_repositories(&policy.spec) {
            Ok(kopiur_api::PolicyRepositories::Single(r)) => std::slice::from_ref(r),
            Ok(kopiur_api::PolicyRepositories::Multi(rs)) => rs,
            Err(_) => return PolicyUse::Unknown,
        };
    if !targets
        .iter()
        .any(|r| r.kind == RepositoryKind::ClusterRepository && r.name == repository)
    {
        return PolicyUse::RepositoryDropped;
    }
    let Some(repo) = repo else {
        return PolicyUse::Unknown;
    };
    // Exhaustive (no `_ =>`): a new execution mode must decide whether its
    // movers can mount a claim in the operator namespace.
    match repo.spec.execution.map(|e| e.mode).unwrap_or_default() {
        ExecutionMode::Central => {}
        ExecutionMode::InNamespace => return PolicyUse::NotCentral,
    }
    let effective = CacheDefaults::merge(
        repo.spec
            .mover_defaults
            .as_ref()
            .and_then(|m| m.cache.as_ref()),
        policy.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
    );
    let persistent = effective.is_some_and(|c| {
        c.capacity.is_some()
            && match c.effective_mode() {
                CacheVolumeMode::Persistent => true,
                CacheVolumeMode::Ephemeral => false,
            }
    });
    if !persistent {
        return PolicyUse::NotPersistent;
    }
    match source_selected {
        Some(false) => PolicyUse::SourceNotSelected,
        Some(true) | None => PolicyUse::InUse,
    }
}

/// Whether a `pvcSelector` source of `policy` selects `source` (a PVC of the
/// policy's namespace). A per-source claim exists only for such a source, so a
/// PVC that no selector matches any more (its label was removed, or the
/// selector was narrowed) gets no further runs, and its claim no further use.
/// Pure.
pub fn policy_selects(policy: &SnapshotPolicy, source: &PersistentVolumeClaim) -> bool {
    policy.spec.sources.iter().any(|s| {
        s.pvc_selector.as_ref().is_some_and(|selector| {
            selector.label_selector.as_ref().is_none_or(|labels| {
                kopiur_api::expand::labels_match_selector(source.labels(), labels)
            })
        })
    })
}

/// The name of the claim `policy` used BESIDE ITSELF for `repository` before
/// that repository ran its movers centrally
/// (`kopiur_api::expand::cache_pvc_name`), or `None` when the policy does not
/// name that `ClusterRepository`. Pure.
pub fn in_namespace_predecessor(policy: &SnapshotPolicy, repository: &str) -> Option<String> {
    let namespace = policy.namespace()?;
    let targets: &[kopiur_api::common::RepositoryRef] =
        match kopiur_api::policy_repositories(&policy.spec).ok()? {
            kopiur_api::PolicyRepositories::Single(r) => std::slice::from_ref(r),
            kopiur_api::PolicyRepositories::Multi(rs) => rs,
        };
    let target = targets
        .iter()
        .find(|r| r.kind == RepositoryKind::ClusterRepository && r.name == repository)?;
    Some(kopiur_api::expand::cache_pvc_name(
        &policy.name_any(),
        &namespace,
        kopiur_api::is_multi_repo(&policy.spec).then_some(target),
    ))
}

/// Whether `pvc` is the in-namespace persistent cache of the `SnapshotPolicy`
/// with UID `policy_uid`: a cache claim, owner-referenced to that policy. Pure.
pub fn is_in_namespace_cache_of(pvc: &PersistentVolumeClaim, policy_uid: &str) -> bool {
    pvc.labels()
        .get(CACHE_PVC_COMPONENT_LABEL)
        .is_some_and(|v| v == CACHE_PVC_COMPONENT)
        && pvc
            .owner_references()
            .iter()
            .any(|r| r.kind == "SnapshotPolicy" && r.uid == policy_uid)
}
