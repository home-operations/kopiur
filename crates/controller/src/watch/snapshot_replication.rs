//! `SnapshotReplication` mappers: either endpoint repository, and the two-hop
//! Secret/ConfigMap → repository → replication joins.

use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use kube::ResourceExt;
use kube::core::PartialObjectMeta;
use kube::runtime::reflector::{ObjectRef, Store};

use kopiur_api::{ClusterRepository, Repository, SnapshotReplication};

use crate::io;

use super::predicates::*;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// Whether a `SnapshotReplication`'s `sourceRef` OR `destinationRef` targets
/// the namespaced `Repository` `(repo_ns, repo_name)` — both endpoints gate its
/// reconcile (readiness, writability, credentials), so a change to EITHER must
/// re-trigger it.
fn srepl_targets_repository(s: &SnapshotReplication, repo_ns: &str, repo_name: &str) -> bool {
    let sns = s.namespace();
    ref_targets_repository(&s.spec.source_ref, sns.as_deref(), repo_ns, repo_name)
        || ref_targets_repository(&s.spec.destination_ref, sns.as_deref(), repo_ns, repo_name)
}

/// Whether a `SnapshotReplication`'s `sourceRef` OR `destinationRef` targets
/// the `ClusterRepository` `name`.
fn srepl_targets_cluster(s: &SnapshotReplication, name: &str) -> bool {
    ref_targets_cluster(&s.spec.source_ref, name)
        || ref_targets_cluster(&s.spec.destination_ref, name)
}

/// SnapshotReplications whose `sourceRef` OR `destinationRef` targets the
/// changed namespaced `Repository` (issue #368): a repository flipping Ready —
/// on either end — resumes a waiting replication at once instead of on its
/// requeue.
pub fn repository_to_snapshot_replications(
    store: &Store<SnapshotReplication>,
    repo: &Repository,
) -> Vec<ObjectRef<SnapshotReplication>> {
    let (Some(ns), name) = (repo.namespace(), repo.name_any()) else {
        return Vec::new();
    };
    select(store, |s: &SnapshotReplication| {
        srepl_targets_repository(s, &ns, &name)
    })
}

/// SnapshotReplications whose `sourceRef` OR `destinationRef` targets the
/// changed `ClusterRepository`.
pub fn cluster_repository_to_snapshot_replications(
    store: &Store<SnapshotReplication>,
    repo: &ClusterRepository,
) -> Vec<ObjectRef<SnapshotReplication>> {
    let name = repo.name_any();
    select(store, |s: &SnapshotReplication| {
        srepl_targets_cluster(s, &name)
    })
}

/// SnapshotReplications whose SOURCE or DESTINATION repository references the
/// changed credential `secret` — a **two-hop join** (secret → referencing
/// `Repository` → replications targeting it), unlike the single-hop
/// [`secret_to_replications`] whose destination is an inline backend. Both hops
/// scan in-memory reflector stores, never `Api::list`. A fixed credential thus
/// re-triggers the replication promptly even when the repository's own reconcile
/// produces no status transition (e.g. it was already `Ready`).
pub fn secret_to_snapshot_replications(
    srepl_store: &Store<SnapshotReplication>,
    repo_store: &Store<Repository>,
    secret: &PartialObjectMeta<Secret>,
) -> Vec<ObjectRef<SnapshotReplication>> {
    let (Some(sec_ns), sec_name) = (secret.namespace(), secret.name_any()) else {
        return Vec::new();
    };
    let hit: Vec<(String, String)> = repo_store
        .state()
        .iter()
        .filter(|r| {
            repo_references_secret(
                &r.spec.backend,
                &r.spec.encryption,
                r.namespace().as_deref(),
                &sec_ns,
                &sec_name,
            )
        })
        .filter_map(|r| r.namespace().map(|ns| (ns, r.name_any())))
        .collect();
    if hit.is_empty() {
        return Vec::new();
    }
    select(srepl_store, |s: &SnapshotReplication| {
        hit.iter()
            .any(|(ns, name)| srepl_targets_repository(s, ns, name))
    })
}

/// As [`secret_to_snapshot_replications`] but joining through the changed
/// secret's referencing `ClusterRepository`s (cluster scope only — the store
/// exists only there).
pub fn secret_to_snapshot_replications_via_cluster(
    srepl_store: &Store<SnapshotReplication>,
    crepo_store: &Store<ClusterRepository>,
    secret: &PartialObjectMeta<Secret>,
) -> Vec<ObjectRef<SnapshotReplication>> {
    let (Some(sec_ns), sec_name) = (secret.namespace(), secret.name_any()) else {
        return Vec::new();
    };
    let hit: Vec<String> = crepo_store
        .state()
        .iter()
        .filter(|r| {
            repo_references_secret(
                &r.spec.backend,
                &r.spec.encryption,
                None,
                &sec_ns,
                &sec_name,
            )
        })
        .map(|r| r.name_any())
        .collect();
    if hit.is_empty() {
        return Vec::new();
    }
    select(srepl_store, |s: &SnapshotReplication| {
        hit.iter().any(|name| srepl_targets_cluster(s, name))
    })
}

/// SnapshotReplications whose SOURCE or DESTINATION repository references the
/// changed TLS-CA `configmap` (same two-hop join as
/// [`secret_to_snapshot_replications`]; a namespaced `Repository`'s bundle must
/// live in the repository's own namespace).
pub fn configmap_to_snapshot_replications(
    srepl_store: &Store<SnapshotReplication>,
    repo_store: &Store<Repository>,
    configmap: &PartialObjectMeta<ConfigMap>,
) -> Vec<ObjectRef<SnapshotReplication>> {
    let (Some(cm_ns), cm_name) = (configmap.namespace(), configmap.name_any()) else {
        return Vec::new();
    };
    let hit: Vec<(String, String)> = repo_store
        .state()
        .iter()
        .filter(|r| {
            io::backend_tls_ca_configmap(&r.spec.backend) == Some(cm_name.as_str())
                && r.namespace().as_deref() == Some(cm_ns.as_str())
        })
        .filter_map(|r| r.namespace().map(|ns| (ns, r.name_any())))
        .collect();
    if hit.is_empty() {
        return Vec::new();
    }
    select(srepl_store, |s: &SnapshotReplication| {
        hit.iter()
            .any(|(ns, name)| srepl_targets_repository(s, ns, name))
    })
}

/// As [`configmap_to_snapshot_replications`] but joining through
/// `ClusterRepository`s (name-only match, like
/// [`configmap_to_cluster_repositories`]).
pub fn configmap_to_snapshot_replications_via_cluster(
    srepl_store: &Store<SnapshotReplication>,
    crepo_store: &Store<ClusterRepository>,
    configmap: &PartialObjectMeta<ConfigMap>,
) -> Vec<ObjectRef<SnapshotReplication>> {
    let cm_name = configmap.name_any();
    let hit: Vec<String> = crepo_store
        .state()
        .iter()
        .filter(|r| io::backend_tls_ca_configmap(&r.spec.backend) == Some(cm_name.as_str()))
        .map(|r| r.name_any())
        .collect();
    if hit.is_empty() {
        return Vec::new();
    }
    select(srepl_store, |s: &SnapshotReplication| {
        hit.iter().any(|name| srepl_targets_cluster(s, name))
    })
}
