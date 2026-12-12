//! The work objects (`Snapshot`, `Restore`, `SnapshotSchedule`,
//! `SnapshotPolicy`, and — for the run-outcomes check — `Maintenance`) the
//! work-scoped checks read, listed once.

use kopiur_api::{Maintenance, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kube::api::{Api, ListParams};

use super::{Outcome, degraded_for};
use crate::ctx::OpsCtx;

/// The work objects the work-scoped checks read, listed once.
#[derive(Default)]
pub struct Work {
    /// Every `Snapshot` in scope.
    pub snapshots: Vec<Snapshot>,
    /// Every `Restore` in scope.
    pub restores: Vec<Restore>,
    /// Every `SnapshotSchedule` in scope.
    pub schedules: Vec<SnapshotSchedule>,
    /// Every `SnapshotPolicy` in scope.
    pub policies: Vec<SnapshotPolicy>,
    /// Every `Maintenance` in scope — listed only when the run-outcomes check
    /// is part of the run, the one check that reads them.
    pub maintenances: Vec<Maintenance>,
    /// Kinds that could not be listed, as the outcome their error mapped to.
    ///
    /// Degradation is **per kind**, never all-or-nothing. A kubeconfig scoped
    /// to Snapshots and Restores but not SnapshotSchedules is ordinary, and
    /// discarding two successful listings because a third 403'd would report
    /// exit 0 with a blocked Snapshot sitting right there — the very failure
    /// mode #359 is about. What listed is still examined; what did not is named
    /// alongside the verdict.
    pub degraded: Vec<Outcome>,
    /// The `Maintenance` listing's degradation, kept apart from
    /// [`Self::degraded`] because only the run-outcomes check reads
    /// Maintenances: a kubeconfig that may not list them must not turn the
    /// stuck-work or recent-failures verdict `NotPermitted`.
    pub maintenance_degraded: Vec<Outcome>,
}

/// Every work object in scope (Snapshots, Restores, schedules, policies, and
/// Maintenances when `with_maintenances`), with the kinds that could not be
/// listed recorded in [`Work::degraded`] / [`Work::maintenance_degraded`]
/// rather than discarding the ones that succeeded.
pub async fn list_work(ctx: &OpsCtx, with_maintenances: bool) -> Work {
    async fn listed<K>(ctx: &OpsCtx, resource: &str, degraded: &mut Vec<Outcome>) -> Vec<K>
    where
        K: kube::Resource<Scope = kube::core::NamespaceResourceScope>
            + Clone
            + std::fmt::Debug
            + serde::de::DeserializeOwned,
        K::DynamicType: Default,
    {
        let api: Api<K> = ctx.scoped_api();
        match api.list(&ListParams::default()).await {
            Ok(l) => l.items,
            Err(e) => {
                degraded.push(degraded_for("list", resource, ctx.scope.namespace(), &e));
                Vec::new()
            }
        }
    }
    let mut degraded = Vec::new();
    let mut maintenance_degraded = Vec::new();
    let maintenances = if with_maintenances {
        listed::<Maintenance>(ctx, "maintenances", &mut maintenance_degraded).await
    } else {
        Vec::new()
    };
    Work {
        snapshots: listed::<Snapshot>(ctx, "snapshots", &mut degraded).await,
        restores: listed::<Restore>(ctx, "restores", &mut degraded).await,
        schedules: listed::<SnapshotSchedule>(ctx, "snapshotschedules", &mut degraded).await,
        policies: listed::<SnapshotPolicy>(ctx, "snapshotpolicies", &mut degraded).await,
        maintenances,
        degraded,
        maintenance_degraded,
    }
}
