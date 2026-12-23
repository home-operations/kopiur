//! Cross-resource watch mappers: turn a change to a *referenced* object into the
//! set of *referrer* CRs that must re-reconcile.
//!
//! The kube `Controller` only re-reconciles its primary kind and its owned
//! children. Every reconciler that *reads* an external referent it does not own —
//! a credential `Secret`, a TLS-CA `ConfigMap`, a `Repository`/`ClusterRepository`,
//! a `SnapshotPolicy` — would otherwise not react when that referent changes
//! (a `Secret` content edit does not even bump the referrer's `generation`). These
//! mappers, wired via `Controller::watches` in [`crate::run`], close that gap so a
//! fixed credential or a repository that just became `Ready` re-triggers its
//! consumers within seconds instead of waiting out a multi-minute requeue.
//!
//! Each mapper reads a reflector [`Store`] of the *referrer* kind (the controller's
//! own store, shared via `Controller::store()`) and scans it in memory — never an
//! `Api::list` per event (the "prefer a shared informer over a list" rule). A
//! non-matching event (most cluster `Secret`s) yields an empty set and triggers
//! nothing.

// In scope for the module docs' intra-doc link only.
#[cfg(doc)]
use kube::runtime::reflector::Store;

mod deleting;
mod labeled_owner;
mod predicates;
mod referents;
mod repository;
mod snapshot_replication;

pub use deleting::{
    cluster_repository_to_deleting_snapshots, cluster_repository_to_pending_snapshots,
    namespace_to_restores, namespace_to_snapshots, repository_to_deleting_snapshots,
    repository_to_pending_snapshots,
};
pub use labeled_owner::server_child_to_cluster_repository;
pub(crate) use predicates::{ref_targets_cluster, ref_targets_repository};
pub use referents::{
    configmap_to_cluster_repositories, configmap_to_replications, configmap_to_repositories,
    secret_to_cluster_repositories, secret_to_replications, secret_to_repositories,
    serviceaccount_to_cluster_repositories, serviceaccount_to_repositories,
    snapshot_meta_to_policy,
};
pub use repository::{
    cluster_repository_to_maintenances, cluster_repository_to_policies,
    cluster_repository_to_replications, cluster_repository_to_restores,
    cluster_repository_to_schedules, policy_to_schedules, policy_to_snapshots, pvc_to_restores,
    repository_to_maintenances, repository_to_policies, repository_to_replications,
    repository_to_restores, repository_to_schedules,
};
pub use snapshot_replication::{
    cluster_repository_to_snapshot_replications, configmap_to_snapshot_replications,
    configmap_to_snapshot_replications_via_cluster, repository_to_snapshot_replications,
    secret_to_snapshot_replications, secret_to_snapshot_replications_via_cluster,
};

#[cfg(test)]
use deleting::{
    deleting_snapshot_targets_repository, pending_snapshot_in_namespace, restore_awaiting_launch,
    snapshot_awaiting_deletion, snapshot_awaiting_launch,
};
#[cfg(test)]
use predicates::{ref_targets_policy, repo_references_secret};

#[cfg(test)]
mod tests;
