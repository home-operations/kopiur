//! The `ClusterRepository` reconciler (ADR §3.2, §2.3).
//!
//! Same storage lifecycle as [`crate::repository`] (connect/create, status,
//! catalog scan), plus the cluster-scoped placement rule for discovered
//! `Snapshot` CRs (ADR §2.3): a discovered snapshot is materialized in the
//! namespace named by its identity hostname **if** that namespace exists and is
//! in `allowedNamespaces`; otherwise it falls back to `catalog.fallbackNamespace`
//! — extended (M4, multi-cluster shared repo) to classify each hostname
//! `Bare`/`OwnCluster`/`ForeignCluster` first (`identityDefaults.cluster`) and
//! drop/collect another cluster's snapshots per `catalog.foreignSnapshots`.
//!
//! [`crate::catalog::decide_cluster_placement`] encodes that rule purely and is
//! unit-tested; the existence check and `Snapshot` creation are the thin IO parts
//! ([`crate::catalog::scan`]).
//!
//! The storage lifecycle is shared with the namespaced reconciler through
//! `crate::repository::shared::RepoObject` — implemented for
//! `ClusterRepository` in `repo_object`, where every cluster-scope fact lives: the Job
//! namespace defaults to the operator's, metrics carry an empty namespace label,
//! the Maintenance lands in `spec.maintenance.namespace` (else the operator's).

mod reconcile;
mod repo_object;
mod scope;
mod server;

pub use reconcile::*;
pub(crate) use scope::*;
pub(crate) use server::*;

#[cfg(test)]
mod tests;
