//! The repositories that hold in-flight work, as they are now.
//!
//! A held object records WHY it was held, but the operator does not always
//! rewrite that record once the hold is over: a `Snapshot` keeps
//! `Ready=False/RepositorySuspended` after it launches, and an error can leave
//! it on work that never launched. So doctor checks the record against the
//! repository itself.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kopiur_api::common::{RepositoryKind, RepositoryRef, normalized_repository_ref, repo_key};
use kopiur_api::consts::READY_CONDITION;
use kopiur_api::snapshot::{effective_repository_ref, repository_ref_for};
use kopiur_api::{
    ClusterRepository, Repository, Restore, RestoreSource, Snapshot, SnapshotPolicy,
    single_repository_ref,
};
use kube::ResourceExt;
use kube::api::Api;

use super::{
    RepoSummary, StuckKind, Work, age_threshold, restore_stuck, snapshot_stuck,
    summarize_repository,
};
use crate::conditions::transition_time;
use crate::ctx::{OpsCtx, Scope};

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

/// The most policies and Snapshots [`read_holders`] reads from outside the
/// run's scope. Work past it is reported as if the read had been refused.
const MAX_OUTSIDE_READS: usize = 50;

/// What held work in scope refers to in a namespace this run did not list.
///
/// Kept apart from the listed work: these objects only say which repository
/// holds something, and no check may report on them.
#[derive(Default)]
pub struct OutsideSources {
    /// `SnapshotPolicy`s a `Snapshot` or `Restore` in scope names.
    pub policies: Vec<SnapshotPolicy>,
    /// `Snapshot`s a `Restore` in scope reads.
    pub snapshots: Vec<Snapshot>,
}

/// Fill in what [`stuck`](super::stuck) needs to check a recorded hold against
/// the repository itself: [`Work::outside`] and [`Work::repositories`].
///
/// Only work whose verdict depends on its repository costs a request: held,
/// and overdue unless the repository excuses it. Each reference is read once,
/// by name. A repository in `listed` is reused; the others are read, because a
/// run may not have listed repositories at all, or only those of one namespace.
/// Whatever cannot be read is left out, and so excuses nothing.
pub async fn read_holders(
    ctx: &OpsCtx,
    work: &mut Work,
    listed: &[RepoSummary],
    threshold: std::time::Duration,
    now: DateTime<Utc>,
) {
    let threshold = age_threshold(threshold);
    for source in outside_sources(work, &ctx.scope, threshold, now) {
        match source {
            SourceRef::Policy { namespace, name } => {
                let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &namespace);
                work.outside.policies.extend(api.get(&name).await.ok());
            }
            SourceRef::Snapshot { namespace, name } => {
                let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &namespace);
                work.outside.snapshots.extend(api.get(&name).await.ok());
            }
        }
    }
    for (key, rref) in holding_repositories(work, threshold, now) {
        let state = match listed.iter().find(|r| r.label() == key) {
            Some(repo) => Some(RepositoryNow::of(repo)),
            None => read_repository(ctx, &rref).await,
        };
        if let Some(state) = state {
            work.repositories.insert(key, state);
        }
    }
}

/// The object a `Snapshot` or `Restore` takes its repository from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SourceRef {
    Policy { namespace: String, name: String },
    Snapshot { namespace: String, name: String },
}

impl SourceRef {
    fn namespace(&self) -> &str {
        match self {
            Self::Policy { namespace, .. } | Self::Snapshot { namespace, .. } => namespace,
        }
    }

    /// The policy `s` runs; `None` when it names its repository itself.
    fn of_snapshot(s: &Snapshot) -> Option<Self> {
        let policy = s.spec.policy_ref.as_ref()?;
        Some(Self::Policy {
            namespace: policy.namespace.clone().or_else(|| s.namespace())?,
            name: policy.name.clone(),
        })
    }

    /// The source of `r`; `None` when `r` has to name its repository itself.
    fn of_restore(r: &Restore) -> Option<Self> {
        match &r.spec.source {
            RestoreSource::SnapshotRef(snapshot) => Some(Self::Snapshot {
                namespace: snapshot.namespace.clone().or_else(|| r.namespace())?,
                name: snapshot.name.clone(),
            }),
            RestoreSource::FromPolicy(from) => Some(Self::Policy {
                namespace: from.namespace.clone().or_else(|| r.namespace())?,
                name: from.name.clone(),
            }),
            RestoreSource::Identity(_) => None,
        }
    }
}

/// **Pure.** The sources outside `scope` that work in it depends on for its
/// verdict, each once, at most [`MAX_OUTSIDE_READS`].
fn outside_sources(
    work: &Work,
    scope: &Scope,
    threshold: chrono::Duration,
    now: DateTime<Utc>,
) -> BTreeSet<SourceRef> {
    let Scope::Namespace(in_scope) = scope else {
        return BTreeSet::new();
    };
    let snapshots = undecided_snapshots(work, threshold, now).filter_map(SourceRef::of_snapshot);
    let restores = undecided_restores(work, threshold, now)
        .filter(|r| r.spec.repository.is_none())
        .filter_map(SourceRef::of_restore);
    let distinct: BTreeSet<SourceRef> = snapshots
        .chain(restores)
        .filter(|source| source.namespace() != in_scope)
        .collect();
    distinct.into_iter().take(MAX_OUTSIDE_READS).collect()
}

/// **Pure.** The `Snapshot`s that are overdue unless their repository excuses
/// them.
fn undecided_snapshots(
    work: &Work,
    threshold: chrono::Duration,
    now: DateTime<Utc>,
) -> impl Iterator<Item = &Snapshot> {
    work.snapshots
        .iter()
        .filter(move |s| repository_decides(now, |repo| snapshot_stuck(s, repo, now, threshold)))
}

/// [`undecided_snapshots`] for `Restore`s.
fn undecided_restores(
    work: &Work,
    threshold: chrono::Duration,
    now: DateTime<Utc>,
) -> impl Iterator<Item = &Restore> {
    work.restores
        .iter()
        .filter(move |r| repository_decides(now, |repo| restore_stuck(r, repo, now, threshold)))
}

/// Whether knowing the repository can change an overdue verdict: `classify`
/// says overdue without it, and not with the most excusing answer there is.
fn repository_decides(
    now: DateTime<Utc>,
    classify: impl Fn(Option<&RepositoryNow>) -> Option<StuckKind>,
) -> bool {
    let most_excusing = RepositoryNow {
        suspended: true,
        not_ready_since: Some(now),
    };
    classify(None) == Some(StuckKind::Overdue)
        && classify(Some(&most_excusing)) != Some(StuckKind::Overdue)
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

/// **Pure.** The repositories that decide some work's verdict, by [`repo_key`].
fn holding_repositories(
    work: &Work,
    threshold: chrono::Duration,
    now: DateTime<Utc>,
) -> BTreeMap<String, RepositoryRef> {
    undecided_snapshots(work, threshold, now)
        .filter_map(|s| snapshot_repository(work, s))
        .chain(undecided_restores(work, threshold, now).filter_map(|r| restore_repository(work, r)))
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
/// ([`effective_repository_ref`]), over the policies this run read.
fn snapshot_repository(work: &Work, s: &Snapshot) -> Option<RepositoryRef> {
    match SourceRef::of_snapshot(s) {
        Some(SourceRef::Policy { namespace, name }) => {
            let policy = find(&work.policies, &work.outside.policies, &namespace, &name)?;
            let rref = effective_repository_ref(s, &policy.spec, &namespace).ok()?;
            Some(normalized_repository_ref(&rref, &namespace))
        }
        // It names its repository itself.
        Some(SourceRef::Snapshot { .. }) | None => own_repository(s),
    }
}

/// The rule the `Restore` reconciler's repository gate uses: an explicit
/// `spec.repository`, else the source's.
fn restore_repository(work: &Work, r: &Restore) -> Option<RepositoryRef> {
    if let Some(rref) = &r.spec.repository {
        return Some(normalized_repository_ref(rref, &r.namespace()?));
    }
    match SourceRef::of_restore(r)? {
        SourceRef::Snapshot { namespace, name } => own_repository(find(
            &work.snapshots,
            &work.outside.snapshots,
            &namespace,
            &name,
        )?),
        SourceRef::Policy { namespace, name } => {
            let policy = find(&work.policies, &work.outside.policies, &namespace, &name)?;
            let rref = single_repository_ref(&policy.spec).ok()?;
            Some(normalized_repository_ref(rref, &namespace))
        }
    }
}

/// The repository a `Snapshot` names on its own, without its policy.
fn own_repository(s: &Snapshot) -> Option<RepositoryRef> {
    Some(normalized_repository_ref(
        &repository_ref_for(s)?,
        &s.namespace()?,
    ))
}

fn find<'a, K: ResourceExt>(
    listed: &'a [K],
    outside: &'a [K],
    namespace: &str,
    name: &str,
) -> Option<&'a K> {
    listed.iter().chain(outside).find(|o| {
        o.meta().name.as_deref() == Some(name) && o.meta().namespace.as_deref() == Some(namespace)
    })
}
