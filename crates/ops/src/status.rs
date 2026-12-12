//! Cluster status roll-up: the cross-CRD join behind `kubectl kopiur status`.
//!
//! Split in two on purpose. [`gather`] is pure kube IO — eight `list` calls,
//! nothing interpreted. [`build_report`] is a pure function from those typed
//! objects to a [`StatusReport`]: it holds every filter and every roll-up rule,
//! and it is testable without a cluster. Rendering (a table, a web page) is the
//! caller's.

mod build;
mod report;
mod rows;

pub use build::*;
pub use report::*;

use kopiur_api::{
    ClusterRepository, Maintenance, Repository, Restore, Snapshot, SnapshotPolicy,
    SnapshotReplication, SnapshotSchedule,
};
use kube::api::{Api, ListParams};

use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

/// Everything one `status` pass reads from the cluster, before any
/// interpretation. `snapshot_replications` is `None` when the CRD is not
/// installed — distinct from an installed-but-empty `Some(vec![])`.
#[derive(Debug, Default)]
pub struct StatusInputs {
    /// Namespaced Repositories in scope.
    pub repositories: Vec<Repository>,
    /// ClusterRepositories (always cluster-scoped).
    pub cluster_repositories: Vec<ClusterRepository>,
    /// SnapshotPolicies in scope.
    pub policies: Vec<SnapshotPolicy>,
    /// SnapshotSchedules in scope.
    pub schedules: Vec<SnapshotSchedule>,
    /// SnapshotReplications in scope; `None` when the CRD is absent.
    pub snapshot_replications: Option<Vec<SnapshotReplication>>,
    /// Maintenances in scope; `None` when the CRD is absent.
    pub maintenances: Option<Vec<Maintenance>>,
    /// Snapshots in scope.
    pub snapshots: Vec<Snapshot>,
    /// Restores in scope.
    pub restores: Vec<Restore>,
}

/// Read everything one `status` pass needs from the cluster. Pure IO — no
/// filtering, no interpretation; [`build_report`] does all of that.
pub async fn gather(ctx: &OpsCtx) -> Result<StatusInputs, OpsError> {
    macro_rules! list {
        ($ty:ty, $kind:literal, $plural:literal) => {{
            let api: Api<$ty> = ctx.scoped_api();
            let ns = ctx.scope.namespace();
            api.list(&ListParams::default())
                .await
                .map_err(|e| classify_kube("list", $kind, $plural, ns, None, e))?
                .items
        }};
    }

    let repositories = list!(Repository, "Repository", "repositories");

    // ClusterRepositories are cluster-scoped whatever the context's scope is.
    let cluster_repositories = {
        let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
        api.list(&ListParams::default())
            .await
            .map_err(|e| {
                classify_kube(
                    "list",
                    "ClusterRepository",
                    "clusterrepositories",
                    None,
                    None,
                    e,
                )
            })?
            .items
    };

    let policies = list!(SnapshotPolicy, "SnapshotPolicy", "snapshotpolicies");
    let schedules = list!(SnapshotSchedule, "SnapshotSchedule", "snapshotschedules");

    // SnapshotReplications and Maintenances. Listed via `list_optional!`
    // rather than `list!` for one reason: each kind is newer than the core
    // four, so a cluster running an older operator 404s the whole resource —
    // that must render as an empty section, not break the entire overview.
    macro_rules! list_optional {
        ($ty:ty, $kind:literal, $plural:literal) => {{
            let api: Api<$ty> = ctx.scoped_api();
            let ns = ctx.scope.namespace();
            match api.list(&ListParams::default()).await {
                Ok(l) => Some(l.items),
                Err(kube::Error::Api(ae)) if ae.code == 404 => None,
                Err(e) => return Err(classify_kube("list", $kind, $plural, ns, None, e)),
            }
        }};
    }
    let snapshot_replications = list_optional!(
        SnapshotReplication,
        "SnapshotReplication",
        "snapshotreplications"
    );
    let maintenances = list_optional!(Maintenance, "Maintenance", "maintenances");

    let snapshots = list!(Snapshot, "Snapshot", "snapshots");
    let restores = list!(Restore, "Restore", "restores");

    Ok(StatusInputs {
        repositories,
        cluster_repositories,
        policies,
        schedules,
        snapshot_replications,
        maintenances,
        snapshots,
        restores,
    })
}

#[cfg(test)]
mod tests;
