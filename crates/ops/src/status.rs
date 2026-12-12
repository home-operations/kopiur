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
    /// SnapshotReplications in scope; `None` when the CRD is absent or the
    /// caller may not list it (then [`Self::notes`] says so).
    pub snapshot_replications: Option<Vec<SnapshotReplication>>,
    /// Maintenances in scope; `None` when the CRD is absent or the caller may
    /// not list it (then [`Self::notes`] says so).
    pub maintenances: Option<Vec<Maintenance>>,
    /// Snapshots in scope.
    pub snapshots: Vec<Snapshot>,
    /// Restores in scope.
    pub restores: Vec<Restore>,
    /// Sections the caller could not read and left out (an optional kind the
    /// caller may not `list`), one actionable line each. Carried onto
    /// [`StatusReport::notes`] so an omitted section is never mistaken for an
    /// empty one.
    pub notes: Vec<String>,
}

/// The note for an optional section left out because the caller may not list
/// `plural` (403). Shared by `kubectl kopiur status` and the console.
pub fn forbidden_section_note(plural: &str) -> String {
    format!(
        "the {plural} section is omitted: your credentials may not list {plural} \
         (403 Forbidden), so this report cannot say whether any exist. Grant `list` on \
         {plural}.kopiur.home-operations.com to see it"
    )
}

/// **Pure.** How a `list` of an OPTIONAL kind (one newer than the core four)
/// lands in [`StatusInputs`]: the items; `None` with no note when the CRD is
/// not served (404 — an older operator); `None` plus a
/// [`forbidden_section_note`] when the caller may not list it (403 — a
/// least-privilege kubeconfig must still get the rest of the overview). Any
/// other error is fatal, as for the core kinds.
pub fn optional_list<T>(
    result: Result<Vec<T>, kube::Error>,
    kind: &'static str,
    plural: &'static str,
    namespace: Option<&str>,
) -> Result<(Option<Vec<T>>, Option<String>), OpsError> {
    match result {
        Ok(items) => Ok((Some(items), None)),
        Err(kube::Error::Api(ae)) if ae.code == 404 => Ok((None, None)),
        Err(kube::Error::Api(ae)) if ae.code == 403 => {
            Ok((None, Some(forbidden_section_note(plural))))
        }
        Err(e) => Err(classify_kube("list", kind, plural, namespace, None, e)),
    }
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
    // rather than `list!`: each kind is newer than the core four, so a cluster
    // running an older operator 404s the whole resource, and a least-privilege
    // kubeconfig may be refused it (403). Neither may break the entire
    // overview — see [`optional_list`].
    let mut notes = Vec::new();
    macro_rules! list_optional {
        ($ty:ty, $kind:literal, $plural:literal) => {{
            let api: Api<$ty> = ctx.scoped_api();
            let listed = api.list(&ListParams::default()).await.map(|l| l.items);
            let (items, note) = optional_list(listed, $kind, $plural, ctx.scope.namespace())?;
            notes.extend(note);
            items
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
        notes,
    })
}

#[cfg(test)]
mod tests;
