use super::*;

// --- delete_job_placement (the cascade Job cannot run in a terminating ns)

#[test]
fn non_terminating_delete_runs_in_the_snapshots_own_namespace() {
    // Status quo for a lone `kubectl delete snapshot`: the Job runs (and is
    // GC'd) next to the Snapshot, whatever the repository's shape.
    for repo_ns in [None, Some("repo-ns"), Some("app")] {
        assert_eq!(
            delete_job_placement(false, "app", repo_ns, Some("kopiur-system")),
            DeleteJobPlacement::RunIn("app".into())
        );
    }
}

#[test]
fn terminating_cluster_repo_runs_in_the_operator_namespace() {
    // The regression the e2e cascade test caught: NamespaceLifecycle rejects
    // creating the delete Job in the terminating namespace, so the cascade
    // must run it where the ClusterRepository's canonical Secret lives.
    assert_eq!(
        delete_job_placement(true, "app", None, Some("kopiur-system")),
        DeleteJobPlacement::RunIn("kopiur-system".into())
    );
}

#[test]
fn terminating_cluster_repo_without_operator_namespace_orphans() {
    // Nowhere survivable to run the Job: fail safe (release the finalizer,
    // keep the snapshot) rather than wedge namespace deletion forever, and
    // tell the operator admin exactly what to set.
    match delete_job_placement(true, "app", None, None) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(reason.contains("KOPIUR_NAMESPACE"), "actionable: {reason}");
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn terminating_namespaced_repo_in_another_namespace_runs_there() {
    // A cross-namespace Repository ref: its credential Secret (and any repo
    // PVC) live in the repository's namespace, which survives the cascade.
    assert_eq!(
        delete_job_placement(true, "app", Some("storage"), Some("kopiur-system")),
        DeleteJobPlacement::RunIn("storage".into())
    );
}

#[test]
fn terminating_namespaced_repo_in_the_same_namespace_orphans() {
    // The Repository dies with the namespace — its Secret/PVC are going
    // away too, so there is nothing survivable to clean against.
    match delete_job_placement(true, "app", Some("app"), Some("kopiur-system")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopia snapshot delete"),
                "actionable: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn terminating_operator_namespace_itself_orphans() {
    // Deleting the operator's own namespace: the fallback host is the
    // terminating namespace, so the cascade must orphan, not wedge.
    match delete_job_placement(true, "kopiur-system", None, Some("kopiur-system")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopiur-system"),
                "names the namespace: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

// --- batch_job_placement (mirrors delete_job_placement, no per-Snapshot
// namespace fallback — a batch always runs at the repository's home) --------

#[test]
fn batch_placement_runs_in_the_namespaced_repos_home_namespace() {
    assert_eq!(
        batch_job_placement(Some("storage"), Some("kopiur-system"), None),
        DeleteJobPlacement::RunIn("storage".into())
    );
    // Terminating elsewhere doesn't matter.
    assert_eq!(
        batch_job_placement(Some("storage"), Some("kopiur-system"), Some("app")),
        DeleteJobPlacement::RunIn("storage".into())
    );
}

#[test]
fn batch_placement_runs_in_the_operator_namespace_for_cluster_repo() {
    assert_eq!(
        batch_job_placement(None, Some("kopiur-system"), None),
        DeleteJobPlacement::RunIn("kopiur-system".into())
    );
}

#[test]
fn batch_placement_orphans_when_repo_namespace_is_terminating() {
    match batch_job_placement(Some("storage"), Some("kopiur-system"), Some("storage")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopia snapshot delete"),
                "actionable: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn batch_placement_orphans_when_operator_namespace_is_terminating() {
    match batch_job_placement(None, Some("kopiur-system"), Some("kopiur-system")) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(
                reason.contains("kopiur-system"),
                "names the namespace: {reason}"
            );
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}

#[test]
fn batch_placement_orphans_when_operator_namespace_unknown() {
    match batch_job_placement(None, None, None) {
        DeleteJobPlacement::OrphanFallback { reason } => {
            assert!(reason.contains("KOPIUR_NAMESPACE"), "actionable: {reason}");
        }
        other => panic!("expected OrphanFallback, got {other:?}"),
    }
}
