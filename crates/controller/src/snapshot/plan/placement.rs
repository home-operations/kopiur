//! Where a deletion mover Job runs: the per-Snapshot and the batched
//! (`snapdel-*`) Job placement decisions.

/// Where a `SnapshotDelete` Job may run. The Kubernetes `NamespaceLifecycle`
/// admission plugin rejects *creating* anything in a terminating namespace, so
/// the namespace-deletion cascade (ADR-0005 §5) can never run its delete Job in
/// the `Snapshot`'s own namespace — it must run where the repository's
/// credentials live, or fall back to orphaning (never wedge the namespace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteJobPlacement {
    /// Create/poll the delete Job in this (non-terminating) namespace.
    RunIn(String),
    /// No surviving namespace can host the Job — orphan the snapshot instead
    /// (fail-safe: release the finalizer, keep the kopia snapshot, say why).
    OrphanFallback {
        /// Human-readable why + fix, surfaced in the `SnapshotOrphaned` event.
        reason: String,
    },
}

/// Decide where the `SnapshotDelete` Job runs. Pure, so the placement matrix is
/// unit-tested without a cluster:
///
/// - Namespace NOT terminating → the `Snapshot`'s own namespace (status quo).
/// - Terminating + namespaced `Repository` in a *different* namespace → the
///   repository's namespace (its credential Secret and any repo PVC live there).
/// - Terminating + `ClusterRepository` → the operator's namespace (where a
///   `ClusterRepository`'s canonical credential Secret lives, and where its
///   maintenance Jobs already run — ADR §3.7).
/// - Terminating + the repository (or operator) namespace IS the terminating
///   namespace, or the operator namespace is unknown → [`OrphanFallback`]:
///   nothing survivable can host the Job, and an uncreatable Job must not wedge
///   namespace deletion forever.
///
/// [`OrphanFallback`]: DeleteJobPlacement::OrphanFallback
pub fn delete_job_placement(
    ns_terminating: bool,
    snapshot_ns: &str,
    repo_namespace: Option<&str>,
    operator_namespace: Option<&str>,
) -> DeleteJobPlacement {
    if !ns_terminating {
        return DeleteJobPlacement::RunIn(snapshot_ns.to_string());
    }
    match repo_namespace {
        Some(rns) if rns != snapshot_ns => DeleteJobPlacement::RunIn(rns.to_string()),
        Some(_) => DeleteJobPlacement::OrphanFallback {
            reason: format!(
                "the Repository is in `{snapshot_ns}`, which is being deleted, so the kopia snapshot \
                 was left in place. Delete it with `kopia snapshot delete` if unwanted"
            ),
        },
        None => match operator_namespace {
            Some(op) if op != snapshot_ns => DeleteJobPlacement::RunIn(op.to_string()),
            Some(op) => DeleteJobPlacement::OrphanFallback {
                reason: format!(
                    "the operator namespace `{op}` is being deleted, so the kopia snapshot was left \
                     in place"
                ),
            },
            None => DeleteJobPlacement::OrphanFallback {
                reason: "KOPIUR_NAMESPACE is unset, so there is nowhere to run the delete Job and \
                         the kopia snapshot was left in place. Fix: set KOPIUR_NAMESPACE on the \
                         controller Deployment"
                    .to_string(),
            },
        },
    }
}

/// Where a BATCH delete Job runs (mass-deletion protection): always the
/// repository's home namespace (`repo_namespace` for a namespaced `Repository`,
/// `operator_namespace` for a `ClusterRepository`), unless that namespace is
/// itself the terminating one, or the operator namespace is unknown →
/// [`DeleteJobPlacement::OrphanFallback`]. Unlike [`delete_job_placement`],
/// there is no "Snapshot's own namespace" fallback — a batch spans many
/// `Snapshot`s (possibly many namespaces), so it always runs at the
/// repository's home.
pub fn batch_job_placement(
    repo_namespace: Option<&str>,
    operator_namespace: Option<&str>,
    terminating_ns: Option<&str>,
) -> DeleteJobPlacement {
    match repo_namespace {
        Some(rns) if terminating_ns != Some(rns) => DeleteJobPlacement::RunIn(rns.to_string()),
        Some(rns) => DeleteJobPlacement::OrphanFallback {
            reason: format!(
                "the Repository is in `{rns}`, which is being deleted, so the kopia snapshots \
                 were left in place. Delete them with `kopia snapshot delete` if unwanted"
            ),
        },
        None => match operator_namespace {
            Some(op) if terminating_ns != Some(op) => DeleteJobPlacement::RunIn(op.to_string()),
            Some(op) => DeleteJobPlacement::OrphanFallback {
                reason: format!(
                    "the operator namespace `{op}` is being deleted, so the kopia snapshots were \
                     left in place"
                ),
            },
            None => DeleteJobPlacement::OrphanFallback {
                reason: "KOPIUR_NAMESPACE is unset, so there is nowhere to run the delete Job and \
                         the kopia snapshots were left in place. Fix: set KOPIUR_NAMESPACE on the \
                         controller Deployment"
                    .to_string(),
            },
        },
    }
}
