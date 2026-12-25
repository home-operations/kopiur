//! The repositories that hold in-flight work, as they are now.
//!
//! A held object records WHY it was held, but the operator does not always
//! rewrite that record once the hold is over: a `Snapshot` keeps
//! `Ready=False/RepositorySuspended` after it launches, and an error can leave
//! it on work that never launched. So doctor checks the record against the
//! repository itself.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use kopiur_api::common::{
    ObjectRef, PolicyRef, RepositoryKind, RepositoryRef, normalized_repository_ref, repo_key,
};
use kopiur_api::consts::READY_CONDITION;
use kopiur_api::snapshot::{effective_repository_ref, repository_ref_for};
use kopiur_api::{
    ClusterRepository, Repository, Restore, RestorePhase, RestoreSource, Snapshot, SnapshotPhase,
    SnapshotPolicy, single_repository_ref,
};
use kube::ResourceExt;
use kube::api::Api;

use super::{RepoSummary, RepositoryHold, Work, summarize_repository};
use crate::conditions::transition_time;
use crate::ctx::OpsCtx;

/// What a repository says about the work it holds, at the time of this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepositoryNow {
    /// `spec.suspend`.
    pub suspended: bool,
    /// When its `Ready` condition turned `False`; `None` while it is not.
    pub not_ready_since: Option<DateTime<Utc>>,
}

impl RepositoryNow {
    fn of(repo: &RepoSummary) -> Self {
        Self {
            suspended: repo.connect.suspended,
            not_ready_since: repo
                .conditions
                .iter()
                .find(|c| c.type_ == READY_CONDITION && c.status == "False")
                .and_then(transition_time),
        }
    }
}

/// Every repository that some in-flight work in `work` says holds it, by
/// [`repo_key`].
///
/// One already in `listed` is reused, and each other one is read once, by
/// name: a run may not have listed repositories at all, or only those of one
/// namespace. Work that nothing holds costs no request. A repository that
/// cannot be read is left out, and so excuses nothing.
pub async fn read_holding_repositories(
    ctx: &OpsCtx,
    work: &Work,
    listed: &[RepoSummary],
) -> BTreeMap<String, RepositoryNow> {
    let mut now: BTreeMap<String, RepositoryNow> = BTreeMap::new();
    for (key, rref) in holding_repositories(work) {
        let known = listed.iter().find(|r| r.label() == key);
        let state = match known {
            Some(repo) => Some(RepositoryNow::of(repo)),
            None => read_repository(ctx, &rref).await,
        };
        if let Some(state) = state {
            now.insert(key, state);
        }
    }
    now
}

/// Read one repository. `rref` is normalized, so it names its own namespace.
async fn read_repository(ctx: &OpsCtx, rref: &RepositoryRef) -> Option<RepositoryNow> {
    let summary = match rref.kind {
        RepositoryKind::Repository => {
            let api: Api<Repository> =
                Api::namespaced(ctx.client.clone(), rref.namespace.as_deref()?);
            summarize_repository(&api.get(&rref.name).await.ok()?)
        }
        RepositoryKind::ClusterRepository => {
            let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
            summarize_repository(&api.get(&rref.name).await.ok()?)
        }
    };
    Some(RepositoryNow::of(&summary))
}

/// **Pure.** The repositories in-flight work says holds it, by [`repo_key`].
fn holding_repositories(work: &Work) -> BTreeMap<String, RepositoryRef> {
    let snapshots = work.snapshots.iter().filter(|s| {
        let status = s.status.as_ref();
        let phase = status.and_then(|st| st.phase.as_ref());
        !phase.is_some_and(SnapshotPhase::is_terminal)
            && RepositoryHold::of_snapshot(s) == Some(RepositoryHold::Suspended)
    });
    let restores = work.restores.iter().filter(|r| {
        r.status.as_ref().is_some_and(|st| {
            !st.phase.as_ref().is_some_and(RestorePhase::is_terminal)
                && RepositoryHold::of_restore(st).is_some()
        })
    });
    snapshots
        .filter_map(|s| snapshot_repository(work, s))
        .chain(restores.filter_map(|r| restore_repository(work, r)))
        .map(|rref| (key(&rref), rref))
        .collect()
}

/// [`repo_key`] of a normalized ref, whose namespace is already its own.
fn key(rref: &RepositoryRef) -> String {
    repo_key(rref, rref.namespace.as_deref().unwrap_or_default())
}

/// **Pure.** The [`repo_key`] of the repository `s` backs up to, or `None` when
/// it cannot be resolved from what this run listed.
pub(super) fn snapshot_repository_key(work: &Work, s: &Snapshot) -> Option<String> {
    snapshot_repository(work, s).as_ref().map(key)
}

/// **Pure.** The [`repo_key`] of the repository `r` reads, or `None` when it
/// cannot be resolved from what this run listed.
pub(super) fn restore_repository_key(work: &Work, r: &Restore) -> Option<String> {
    restore_repository(work, r).as_ref().map(key)
}

/// The rule the `Snapshot` reconciler launches by
/// ([`effective_repository_ref`]), over the listed policies.
fn snapshot_repository(work: &Work, s: &Snapshot) -> Option<RepositoryRef> {
    let namespace = s.namespace()?;
    let Some(PolicyRef {
        name,
        namespace: policy_ns,
    }) = s.spec.policy_ref.as_ref()
    else {
        return Some(normalized_repository_ref(
            &repository_ref_for(s)?,
            &namespace,
        ));
    };
    let policy_ns = policy_ns.as_deref().unwrap_or(&namespace);
    let policy = listed_policy(work, policy_ns, name)?;
    let rref = effective_repository_ref(s, &policy.spec, policy_ns).ok()?;
    Some(normalized_repository_ref(&rref, policy_ns))
}

/// The rule the `Restore` reconciler's repository gate uses: an explicit
/// `spec.repository`, else the source's.
fn restore_repository(work: &Work, r: &Restore) -> Option<RepositoryRef> {
    let namespace = r.namespace()?;
    if let Some(rref) = &r.spec.repository {
        return Some(normalized_repository_ref(rref, &namespace));
    }
    match &r.spec.source {
        RestoreSource::SnapshotRef(ObjectRef {
            name,
            namespace: snap_ns,
        }) => {
            let snap_ns = snap_ns.as_deref().unwrap_or(&namespace);
            let snapshot = work.snapshots.iter().find(|s| {
                s.metadata.name.as_ref() == Some(name) && s.namespace().as_deref() == Some(snap_ns)
            })?;
            Some(normalized_repository_ref(
                &repository_ref_for(snapshot)?,
                snap_ns,
            ))
        }
        RestoreSource::FromPolicy(from) => {
            let policy_ns = from.namespace.as_deref().unwrap_or(&namespace);
            let policy = listed_policy(work, policy_ns, &from.name)?;
            let rref = single_repository_ref(&policy.spec).ok()?;
            Some(normalized_repository_ref(rref, policy_ns))
        }
        RestoreSource::Identity(_) => None,
    }
}

fn listed_policy<'a>(work: &'a Work, namespace: &str, name: &str) -> Option<&'a SnapshotPolicy> {
    work.policies.iter().find(|p| {
        p.metadata.name.as_deref() == Some(name) && p.namespace().as_deref() == Some(namespace)
    })
}
