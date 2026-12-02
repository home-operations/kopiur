use super::*;

// --- #168 gate: no verify before a verifiable snapshot exists ---

#[test]
fn gated_when_no_successful_and_no_discovered_is_not_due() {
    // The #168 regression: a brand-new policy (no successful backup, adopted-repo
    // escape hatch closed) must NOT be due, even though tier_after makes the
    // first slot past-due. Fails on pre-gate code (which returned Some(Deep)).
    let v = verification(Some("*/5 * * * *"), Some("0 3 * * 0"));
    let unlocked = verification_unlocked(false, false);
    assert!(!unlocked);
    assert!(
        due_tier(&v, "seed", None, Utc::now(), None, unlocked).is_none(),
        "no snapshot to verify → nothing due"
    );
}

#[test]
fn unlocked_by_successful_snapshot_is_due() {
    let v = verification(Some("*/5 * * * *"), Some("0 3 * * 0"));
    let unlocked = verification_unlocked(true, false);
    assert!(unlocked);
    assert!(due_tier(&v, "seed", None, Utc::now(), None, unlocked).is_some());
}

#[test]
fn unlocked_by_discovered_snapshot_is_due_adopted_repo_escape_hatch() {
    // Adopted repo (05-adopt-existing-repo): no Succeeded snapshot for this policy,
    // but the repo carries discovered CRs. Deep verify works there, so the gate
    // must open on the discovered signal alone.
    let v = verification(Some("*/5 * * * *"), Some("0 3 * * 0"));
    let unlocked = verification_unlocked(false, true);
    assert!(unlocked);
    assert!(due_tier(&v, "seed", None, Utc::now(), None, unlocked).is_some());
}

#[test]
fn namespaced_repo_same_namespace_as_policy_probes_that_namespace() {
    // Same-namespace ref (the common case): the repo's own namespace happens to
    // equal the referencing policy's — unchanged behavior from before this fix.
    assert_eq!(
        discovered_probe_scope(Some("billing")),
        DiscoveredProbeScope::Namespace("billing".into())
    );
}

#[test]
fn namespaced_repo_cross_namespace_ref_probes_the_repos_own_namespace() {
    // Cross-namespace RepositoryRef (crates/api/src/validate/repository/refs.rs, `validate_repository_ref`):
    // a SnapshotPolicy can live in one namespace while referencing an adopted
    // Repository that lives in another. Discovered Snapshot CRs materialize in
    // the REPOSITORY's own namespace (Placement::Namespace, repository.rs:1299),
    // so the probe must follow the repo, not the policy. A pre-fix
    // `discovered_probe_scope(false, policy_namespace)` would probe "billing"
    // here and never see the discovered rows in "storage" — this assertion fails
    // on that code.
    assert_eq!(
        discovered_probe_scope(Some("storage")),
        DiscoveredProbeScope::Namespace("storage".into())
    );
}

#[test]
fn cluster_repo_probes_cluster_wide_so_adopted_repos_unlock() {
    // Regression for the escape hatch no-op: a ClusterRepository's discovered rows
    // land in per-identity namespaces (Placement::Cluster) — generally NOT any
    // single namespace — so the probe MUST be cluster-wide, or an adopted
    // ClusterRepository never unlocks verification before its first child backup.
    assert_eq!(
        discovered_probe_scope(None),
        DiscoveredProbeScope::ClusterWide
    );
}
