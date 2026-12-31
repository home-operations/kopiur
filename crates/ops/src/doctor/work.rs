//! The work objects (`Snapshot`, `Restore`, `SnapshotSchedule`,
//! `SnapshotPolicy`, and — for the run-outcomes check — `Maintenance`) the
//! work-scoped checks read, listed once.

use std::collections::BTreeMap;

use kopiur_api::{Maintenance, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kube::api::{Api, ListParams};

use super::{DoctorCheck, DoctorParams, Outcome, OutsideSources, RepositoryNow, degraded_for};
use crate::ctx::OpsCtx;

/// One kind [`list_work`] can list. Closed, so a check's [`WorkKind::read_by`]
/// answer is exhaustive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkKind {
    /// `Snapshot`s.
    Snapshots,
    /// `Restore`s.
    Restores,
    /// `SnapshotSchedule`s.
    Schedules,
    /// `SnapshotPolicy`s.
    Policies,
    /// `Maintenance`s.
    Maintenances,
}

impl WorkKind {
    /// Every kind, in listing order.
    pub const ALL: [WorkKind; 5] = [
        WorkKind::Snapshots,
        WorkKind::Restores,
        WorkKind::Schedules,
        WorkKind::Policies,
        WorkKind::Maintenances,
    ];

    /// The plural resource name, as RBAC and the apiserver spell it.
    pub fn resource(self) -> &'static str {
        match self {
            WorkKind::Snapshots => "snapshots",
            WorkKind::Restores => "restores",
            WorkKind::Schedules => "snapshotschedules",
            WorkKind::Policies => "snapshotpolicies",
            WorkKind::Maintenances => "maintenances",
        }
    }

    /// **Pure.** The kinds `check` reads — so only THEIR listing failures
    /// degrade it. Exhaustive: a new check must say what it reads.
    pub fn read_by(check: DoctorCheck) -> &'static [WorkKind] {
        match check {
            DoctorCheck::NoStuckWork | DoctorCheck::RecentFailures => &[
                WorkKind::Snapshots,
                WorkKind::Restores,
                WorkKind::Schedules,
                WorkKind::Policies,
            ],
            DoctorCheck::RunOutcomes => &[
                WorkKind::Schedules,
                WorkKind::Policies,
                WorkKind::Maintenances,
            ],
            DoctorCheck::CrdsInstalled
            | DoctorCheck::ControllerRunning
            | DoctorCheck::WebhookRunning
            | DoctorCheck::WebhookAdmits
            | DoctorCheck::RepositoriesReady
            | DoctorCheck::CredentialsPresent
            | DoctorCheck::SnapshotReplications
            | DoctorCheck::RecentWarnings => &[],
        }
    }
}

/// **Pure.** The kinds this run must list: the union of what its selected
/// checks read ([`WorkKind::read_by`]), in [`WorkKind::ALL`] order. A
/// `?checks=run-outcomes` run lists no Snapshots or Restores.
pub fn work_kinds_for(params: &DoctorParams) -> Vec<WorkKind> {
    WorkKind::ALL
        .into_iter()
        .filter(|kind| {
            DoctorCheck::ALL
                .iter()
                .any(|c| params.wants(*c) && WorkKind::read_by(*c).contains(kind))
        })
        .collect()
}

/// The work objects the work-scoped checks read, listed once.
#[derive(Default)]
pub struct Work {
    /// Every `Snapshot` in scope (empty when not listed).
    pub snapshots: Vec<Snapshot>,
    /// Every `Restore` in scope (empty when not listed).
    pub restores: Vec<Restore>,
    /// Every `SnapshotSchedule` in scope.
    pub schedules: Vec<SnapshotSchedule>,
    /// Every `SnapshotPolicy` in scope.
    pub policies: Vec<SnapshotPolicy>,
    /// Every `Maintenance` in scope — listed only when the run-outcomes check
    /// is part of the run, the one check that reads them.
    pub maintenances: Vec<Maintenance>,
    /// Kinds that could not be listed, each with the outcome its error mapped
    /// to.
    ///
    /// Degradation is **per kind**, never all-or-nothing. A kubeconfig scoped
    /// to Snapshots and Restores but not SnapshotSchedules is ordinary, and
    /// discarding two successful listings because a third 403'd would report
    /// exit 0 with a blocked Snapshot sitting right there — the very failure
    /// mode #359 is about. What listed is still examined; what did not is named
    /// alongside the verdict of each check that reads it
    /// ([`Work::degraded_for`]) — and only those checks.
    pub degraded: Vec<(WorkKind, Outcome)>,
    /// Objects outside the scope that some held work here takes its repository
    /// from ([`read_holders`](super::read_holders)).
    pub outside: OutsideSources,
    /// The repositories that hold some of this work, as they are now, by
    /// `repo_key` ([`read_holders`](super::read_holders)).
    /// One that is missing could not be read, and excuses nothing.
    pub repositories: BTreeMap<String, RepositoryNow>,
}

impl Work {
    /// The holding repository with this key, if it could be resolved and read.
    pub(super) fn repository_now(&self, key: Option<String>) -> Option<&RepositoryNow> {
        self.repositories.get(&key?)
    }

    /// The degradations of the kinds `check` reads.
    pub fn degraded_for(&self, check: DoctorCheck) -> Vec<Outcome> {
        let reads = WorkKind::read_by(check);
        self.degraded
            .iter()
            .filter(|(kind, _)| reads.contains(kind))
            .map(|(_, outcome)| outcome.clone())
            .collect()
    }
}

/// Every work object of `kinds` in scope ([`work_kinds_for`]), with the kinds
/// that could not be listed recorded in [`Work::degraded`] rather than
/// discarding the ones that succeeded.
pub async fn list_work(ctx: &OpsCtx, kinds: &[WorkKind]) -> Work {
    async fn listed<K>(
        ctx: &OpsCtx,
        kind: WorkKind,
        kinds: &[WorkKind],
        degraded: &mut Vec<(WorkKind, Outcome)>,
    ) -> Vec<K>
    where
        K: kube::Resource<Scope = kube::core::NamespaceResourceScope>
            + Clone
            + std::fmt::Debug
            + serde::de::DeserializeOwned,
        K::DynamicType: Default,
    {
        if !kinds.contains(&kind) {
            return Vec::new();
        }
        let api: Api<K> = ctx.scoped_api();
        match api.list(&ListParams::default()).await {
            Ok(l) => l.items,
            Err(e) => {
                let outcome = degraded_for("list", kind.resource(), ctx.scope.namespace(), &e);
                degraded.push((kind, outcome));
                Vec::new()
            }
        }
    }
    let mut degraded = Vec::new();
    Work {
        snapshots: listed(ctx, WorkKind::Snapshots, kinds, &mut degraded).await,
        restores: listed(ctx, WorkKind::Restores, kinds, &mut degraded).await,
        schedules: listed(ctx, WorkKind::Schedules, kinds, &mut degraded).await,
        policies: listed(ctx, WorkKind::Policies, kinds, &mut degraded).await,
        maintenances: listed(ctx, WorkKind::Maintenances, kinds, &mut degraded).await,
        degraded,
        outside: OutsideSources::default(),
        repositories: BTreeMap::new(),
    }
}
