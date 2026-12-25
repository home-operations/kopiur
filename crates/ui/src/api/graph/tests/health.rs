//! Node and edge health: phases, repository/maintenance health and replication run health.

use super::*;

#[test]
fn node_health_follows_phase_and_the_unknown_phase_is_unknown() {
    let graph = built();
    let by_id = |id: &str| {
        graph
            .nodes
            .iter()
            .find(|n| n.id == id)
            .unwrap_or_else(|| panic!("{id} is a node"))
    };
    assert_eq!(by_id("Repository/media/nas").health, Health::Healthy);
    assert_eq!(
        by_id("Repository/media/mirror").health,
        Health::Unknown,
        "`phase: Weird` must degrade to Unknown, never to Ready"
    );
    assert_eq!(
        by_id("ClusterRepository/shared-selector").health,
        Health::Degraded
    );
}

#[test]
fn replication_edges_carry_their_cron_and_their_run_health() {
    let graph = built();
    let snap = graph
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::SnapshotReplication)
        .unwrap();
    assert_eq!(snap.from, "Repository/media/nas");
    assert_eq!(snap.to, "ClusterRepository/shared-list");
    assert_eq!(snap.label.as_deref(), Some("0 3 * * *"));
    assert_eq!(snap.health, Health::Healthy);

    let blob = graph
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::RepositoryReplication)
        .unwrap();
    assert_eq!(blob.from, "Repository/media/nas");
    assert_eq!(blob.to, "Backend/media/blobsync");
    assert_eq!(blob.health, Health::Failed, "a failed run is a failed edge");
}

#[test]
fn repository_health_is_a_total_table() {
    let fail_gate = vec![GateHit {
        condition: "DeletionHeld".into(),
        reason: "DeletionProtectionEngaged".into(),
        severity: GateSeverityView::Error,
        message: "held".into(),
    }];
    let warn_gate = vec![GateHit {
        condition: "MoverPermitted".into(),
        reason: "PrivilegedMoverNotPermitted".into(),
        severity: GateSeverityView::Warning,
        message: "not opted in".into(),
    }];

    assert_eq!(
        repository_health(Some(&RepositoryPhase::Ready), false, &[]),
        Health::Healthy
    );
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Degraded), false, &[]),
        Health::Degraded
    );
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Failed), false, &[]),
        Health::Failed
    );
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Pending), false, &[]),
        Health::Pending
    );
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Initializing), false, &[]),
        Health::Pending
    );
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Unknown("Weird".into())), false, &[]),
        Health::Unknown
    );
    assert_eq!(repository_health(None, false, &[]), Health::Unknown);

    // Suspension wins over everything: the user asked for it.
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Ready), true, &fail_gate),
        Health::Suspended
    );
    // A failing gate wins over a Ready phase — that pairing IS #359.
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Ready), false, &fail_gate),
        Health::Failed
    );
    // A warning gate does not, on its own, turn a node red.
    assert_eq!(
        repository_health(Some(&RepositoryPhase::Ready), false, &warn_gate),
        Health::Healthy
    );
}

#[test]
fn a_failing_maintenance_degrades_an_otherwise_healthy_repository() {
    let repos = fixture().repositories;
    let maint: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maint, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  schedule:
    quick: { cron: "0 * * * *" }
    full: { cron: "0 4 * * 0" }
  ownership: { owner: kopiur/media/nas }
status:
  full: { consecutiveFailures: 3 }
"#,
    );
    let maintenances = vec![Arc::new(maint)];
    let graph = build(&GraphInputs {
        repositories: &repos,
        cluster_repositories: &[],
        policies: &[],
        snapshot_replications: &[],
        repository_replications: &[],
        maintenances: &maintenances,
        listed: &all_listed(),
        now: Utc::now(),
    });
    let nas = graph
        .nodes
        .iter()
        .find(|n| n.id == "Repository/media/nas")
        .unwrap();
    assert_eq!(
        nas.health,
        Health::Degraded,
        "a repository whose compaction keeps failing is not healthy, however Ready it looks"
    );
    // The unknown-phase repository is not "upgraded" by an unrelated
    // maintenance: only Healthy is downgraded.
    let mirror = graph
        .nodes
        .iter()
        .find(|n| n.id == "Repository/media/mirror")
        .unwrap();
    assert_eq!(mirror.health, Health::Unknown);
}

/// The B-I1 regression guard. `covers_repository` resolves an absent ref
/// namespace against the Maintenance's OWN namespace, so a `Maintenance` in
/// `backup` pointing at `Repository nas` must not govern
/// `Repository/media/nas`. Same-named repositories across namespaces are the
/// normal case here; the fleet graph once coloured one namespace's repository
/// degraded because a different namespace's compaction was failing.
#[test]
fn a_failing_maintenance_in_another_namespace_does_not_degrade_this_repository() {
    let repos = fixture().repositories;
    let elsewhere: Maintenance = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Maintenance
metadata: { name: nas-maint, namespace: backup }
spec:
  repository: { kind: Repository, name: nas }
  schedule:
    quick: { cron: "0 * * * *" }
    full: { cron: "0 4 * * 0" }
  ownership: { owner: kopiur/backup/nas }
status:
  full: { consecutiveFailures: 9 }
"#,
    );
    let maintenances = vec![Arc::new(elsewhere)];
    let graph = build(&GraphInputs {
        repositories: &repos,
        cluster_repositories: &[],
        policies: &[],
        snapshot_replications: &[],
        repository_replications: &[],
        maintenances: &maintenances,
        listed: &all_listed(),
        now: Utc::now(),
    });
    let nas = graph
        .nodes
        .iter()
        .find(|n| n.id == "Repository/media/nas")
        .unwrap();
    assert_eq!(
        nas.health,
        Health::Healthy,
        "backup/nas's failing compaction says nothing about media/nas"
    );
}

/// #689 finding 2: the UI showed a running replication as "Suspended"
/// because a stale `phase: Suspended` outlived `suspend: false`. Every
/// phase x suspend combination is pinned: `spec.suspend` is the only
/// source of "suspended".
#[test]
fn replication_edge_health_takes_suspension_from_the_spec_only() {
    use kopiur_ui_model::views::ReplicationPhaseView as P;
    let phases = [
        None,
        Some(P::Pending),
        Some(P::Replicating),
        Some(P::Succeeded),
        Some(P::Failed),
        Some(P::Suspended),
        Some(P::Unknown {
            raw: "Weird".into(),
        }),
    ];
    for phase in &phases {
        assert_eq!(
            replication_edge_health(phase.as_ref(), true),
            Health::Suspended,
            "suspend: true wins over {phase:?}"
        );
        let resumed = replication_edge_health(phase.as_ref(), false);
        assert_ne!(
            resumed,
            Health::Suspended,
            "suspend: false must never read as suspended ({phase:?})"
        );
        let want = match phase {
            Some(P::Succeeded) => Health::Healthy,
            Some(P::Pending | P::Replicating | P::Suspended) => Health::Pending,
            Some(P::Failed) => Health::Failed,
            Some(P::Unknown { .. }) | None => Health::Unknown,
        };
        assert_eq!(resumed, want, "{phase:?}");
    }
}
