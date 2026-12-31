//! External referents → referrers: a Snapshot (metadata) to its owning
//! policy, and credential `Secret` / TLS-CA `ConfigMap` / workload-identity
//! `ServiceAccount` changes to the repositories and replications that read them.

use k8s_openapi::api::core::v1::{ConfigMap, Secret, ServiceAccount};
use kube::ResourceExt;
use kube::core::PartialObjectMeta;
use kube::runtime::reflector::{ObjectRef, Store};

use kopiur_api::{ClusterRepository, Repository, RepositoryReplication, Snapshot, SnapshotPolicy};

use crate::io;

use super::predicates::*;

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

// --- #382 M4: Snapshot (metadata) -> owning SnapshotPolicy -------------------

/// The `SnapshotPolicy` a changed `Snapshot` belongs to, via the config label —
/// the GFS-retention prompt-retrigger mapping. Takes the METADATA-ONLY watch
/// event (#382 M4): the mapper reads nothing but the label and the namespace,
/// so decoding full `Snapshot` objects on this trigger stream was pure
/// apiserver/CPU waste. Rows without the label (discovered, raw-applied) map to
/// nothing by design — see the CONFIG_LABEL data-safety contract in `consts`.
///
/// The label value is `label_value(policy)` (#887): the name when it fits 63
/// characters, a one-way hash past that, so it is resolved through the policy
/// `store` rather than read back as a name.
pub fn snapshot_meta_to_policy(
    store: &Store<SnapshotPolicy>,
    snapshot: &PartialObjectMeta<Snapshot>,
) -> Option<ObjectRef<SnapshotPolicy>> {
    match (
        snapshot.labels().get(crate::consts::CONFIG_LABEL),
        snapshot.namespace(),
    ) {
        (Some(value), Some(ns)) => super::labeled_owner::policy_for_config_label(store, &ns, value),
        (None, _) | (_, None) => None,
    }
}

// --- M2: Secret / ConfigMap -> repository -----------------------------------

/// Repositories that reference the changed `secret` (password or backend auth).
pub fn secret_to_repositories(
    store: &Store<Repository>,
    secret: &PartialObjectMeta<Secret>,
) -> Vec<ObjectRef<Repository>> {
    let (Some(sec_ns), sec_name) = (secret.namespace(), secret.name_any()) else {
        return Vec::new();
    };
    select(store, |r: &Repository| {
        repo_references_secret(
            &r.spec.backend,
            &r.spec.encryption,
            r.namespace().as_deref(),
            &sec_ns,
            &sec_name,
        )
    })
}

/// ClusterRepositories that reference the changed `secret`.
pub fn secret_to_cluster_repositories(
    store: &Store<ClusterRepository>,
    secret: &PartialObjectMeta<Secret>,
) -> Vec<ObjectRef<ClusterRepository>> {
    let (Some(sec_ns), sec_name) = (secret.namespace(), secret.name_any()) else {
        return Vec::new();
    };
    select(store, |r: &ClusterRepository| {
        // Cluster-scoped: refs pin their own namespace (repo_ns = None).
        repo_references_secret(
            &r.spec.backend,
            &r.spec.encryption,
            None,
            &sec_ns,
            &sec_name,
        )
    })
}

/// Repositories whose backend's `auth.workloadIdentity` names the changed
/// ServiceAccount (matched in the repository's own namespace, where its
/// bootstrap mover runs). Creating the SA un-sticks a repository blocked on the
/// `MissingDependency` preflight immediately, instead of waiting out the
/// requeue backoff (the reconcile-on-referent-change rule).
pub fn serviceaccount_to_repositories(
    store: &Store<Repository>,
    sa: &PartialObjectMeta<ServiceAccount>,
) -> Vec<ObjectRef<Repository>> {
    let (Some(sa_ns), sa_name) = (sa.namespace(), sa.name_any()) else {
        return Vec::new();
    };
    select(store, |r: &Repository| {
        kopiur_api::creds::backend_workload_identity(&r.spec.backend).is_some_and(|(wi, _)| {
            wi.service_account_name == sa_name && r.namespace().as_deref() == Some(sa_ns.as_str())
        })
    })
}

/// ClusterRepositories whose backend's `auth.workloadIdentity` names the changed
/// ServiceAccount. Matched by **name only**: a ClusterRepository's movers run in
/// many namespaces (bootstrap in the placement namespace, consumers in theirs),
/// so any namespace's SA of that name may be the one a blocked reconcile waits
/// on — a rare spurious re-reconcile is cheap and idempotent.
pub fn serviceaccount_to_cluster_repositories(
    store: &Store<ClusterRepository>,
    sa: &PartialObjectMeta<ServiceAccount>,
) -> Vec<ObjectRef<ClusterRepository>> {
    let sa_name = sa.name_any();
    select(store, |r: &ClusterRepository| {
        kopiur_api::creds::backend_workload_identity(&r.spec.backend)
            .is_some_and(|(wi, _)| wi.service_account_name == sa_name)
    })
}

/// RepositoryReplications that reference the changed `secret` as their *destination*
/// backend's auth credential. (`sync-to` is a blob copy — the destination inherits
/// the source repository's password, so there is no separate destination password to
/// watch.) A change to the *source* repository's Secret instead re-reconciles the
/// source `Repository`/`ClusterRepository`, which re-triggers this replication via
/// the source-ref watch ([`repository_to_replications`]).
pub fn secret_to_replications(
    store: &Store<RepositoryReplication>,
    secret: &PartialObjectMeta<Secret>,
) -> Vec<ObjectRef<RepositoryReplication>> {
    let (Some(sec_ns), sec_name) = (secret.namespace(), secret.name_any()) else {
        return Vec::new();
    };
    select(store, |repl: &RepositoryReplication| {
        let repl_ns = repl.namespace();
        repl.spec.destination.auth_secret_ref().is_some_and(|a| {
            a.name == sec_name
                && a.namespace.as_deref().or(repl_ns.as_deref()) == Some(sec_ns.as_str())
        })
    })
}

/// Repositories that reference the changed TLS-CA `configmap`. A `ConfigMapKeyRef`
/// carries no namespace, so for a namespaced `Repository` we require the ConfigMap
/// to live in the repo's namespace.
pub fn configmap_to_repositories(
    store: &Store<Repository>,
    configmap: &PartialObjectMeta<ConfigMap>,
) -> Vec<ObjectRef<Repository>> {
    let (Some(cm_ns), cm_name) = (configmap.namespace(), configmap.name_any()) else {
        return Vec::new();
    };
    select(store, |r: &Repository| {
        io::backend_tls_ca_configmap(&r.spec.backend) == Some(cm_name.as_str())
            && r.namespace().as_deref() == Some(cm_ns.as_str())
    })
}

/// RepositoryReplications whose *destination* backend references the changed
/// TLS-CA `configmap`. The destination is an INLINE `Backend` on the namespaced
/// CR (no Repository object behind it), so its `caBundleRef` resolves in the
/// RepositoryReplication's OWN namespace — the ConfigMap must live there to
/// match. A change to the *source* repository's CA instead re-reconciles the
/// source `Repository`/`ClusterRepository`, which re-triggers this replication
/// via the source-ref watch ([`repository_to_replications`]) — the same split
/// as [`secret_to_replications`].
pub fn configmap_to_replications(
    store: &Store<RepositoryReplication>,
    configmap: &PartialObjectMeta<ConfigMap>,
) -> Vec<ObjectRef<RepositoryReplication>> {
    let (Some(cm_ns), cm_name) = (configmap.namespace(), configmap.name_any()) else {
        return Vec::new();
    };
    select(store, |repl: &RepositoryReplication| {
        let ca = repl.spec.destination.tls_ca_bundle_ref();
        ca.and_then(|c| c.config_map_name.as_deref()) == Some(cm_name.as_str())
            && repl.namespace().as_deref() == Some(cm_ns.as_str())
    })
}

/// ClusterRepositories that reference the changed TLS-CA `configmap`. A cluster
/// repo's `caBundleRef` has no namespace, so this matches by ConfigMap *name* only
/// (an over-trigger at worst re-runs an idempotent reconcile).
pub fn configmap_to_cluster_repositories(
    store: &Store<ClusterRepository>,
    configmap: &PartialObjectMeta<ConfigMap>,
) -> Vec<ObjectRef<ClusterRepository>> {
    let cm_name = configmap.name_any();
    select(store, |r: &ClusterRepository| {
        io::backend_tls_ca_configmap(&r.spec.backend) == Some(cm_name.as_str())
    })
}
