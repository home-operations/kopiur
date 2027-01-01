use super::*;

#[test]
fn build_managed_maintenance_for_namespaced_repository() {
    let spec = RepositoryMaintenanceSpec::default();
    let m = build_managed_maintenance(
        RepositoryKind::Repository,
        "nas",
        "apps",
        &spec,
        dummy_owner("Repository", "nas"),
        None,
    );
    // 1:1 naming, lives in the repository's namespace, owned by the repo.
    assert_eq!(m.metadata.name.as_deref(), Some("nas"));
    assert_eq!(m.metadata.namespace.as_deref(), Some("apps"));
    assert!(is_managed_by(&m, "Repository", "nas"));
    // Same-namespace ref (namespace omitted), default schedule, default lease.
    assert_eq!(m.spec.repository.kind, RepositoryKind::Repository);
    assert_eq!(m.spec.repository.name, "nas");
    assert!(m.spec.repository.namespace.is_none());
    assert_eq!(m.spec.schedule, default_maintenance_schedule());
    assert_eq!(m.spec.ownership.owner, "kopiur/apps/nas");
    assert!(m.spec.ownership.owner_aliases.is_empty());
    assert_eq!(
        m.spec.ownership.takeover_policy,
        kopiur_api::TakeoverPolicy::Never
    );
}

#[test]
fn build_managed_maintenance_for_namespaced_repository_with_cluster_gains_alias() {
    // M6: once identityDefaults.cluster is set, the managed CR's lease is
    // cluster-qualified AND carries the pre-cluster lease as its sole alias —
    // the migration path so turning cluster identity on doesn't make the
    // repository's own prior lease look foreign to itself.
    let spec = RepositoryMaintenanceSpec::default();
    let m = build_managed_maintenance(
        RepositoryKind::Repository,
        "nas",
        "apps",
        &spec,
        dummy_owner("Repository", "nas"),
        Some("east"),
    );
    assert_eq!(m.spec.ownership.owner, "kopiur/east/apps/nas");
    assert_eq!(m.spec.ownership.owner_aliases, vec!["kopiur/apps/nas"]);
}

#[test]
fn build_managed_maintenance_for_cluster_repository_uses_overrides() {
    use kopiur_api::common::CronSpec;
    use kopiur_api::{MaintenanceSchedule, TakeoverPolicy};
    let spec = RepositoryMaintenanceSpec {
        enabled: true,
        schedule: Some(MaintenanceSchedule {
            quick: CronSpec {
                cron: "0 */2 * * *".into(),
                jitter: None,
                timezone: None,
            },
            full: CronSpec {
                cron: "0 1 * * *".into(),
                jitter: None,
                timezone: None,
            },
            timezone: Some("UTC".into()),
        }),
        takeover_policy: Some(TakeoverPolicy::Force),
        namespace: Some("kopia-system".into()),
        ..Default::default()
    };
    let m = build_managed_maintenance(
        RepositoryKind::ClusterRepository,
        "hetzner",
        "kopia-system",
        &spec,
        dummy_owner("ClusterRepository", "hetzner"),
        None,
    );
    assert_eq!(m.metadata.namespace.as_deref(), Some("kopia-system"));
    assert_eq!(m.spec.repository.kind, RepositoryKind::ClusterRepository);
    // Cluster ref must never carry a namespace.
    assert!(m.spec.repository.namespace.is_none());
    assert_eq!(m.spec.schedule.quick.cron, "0 */2 * * *");
    assert_eq!(m.spec.ownership.owner, "kopiur/clusterrepository/hetzner");
    assert!(m.spec.ownership.owner_aliases.is_empty());
    assert_eq!(m.spec.ownership.takeover_policy, TakeoverPolicy::Force);
}

#[test]
fn build_managed_maintenance_for_cluster_repository_with_cluster_gains_alias() {
    let spec = RepositoryMaintenanceSpec::default();
    let m = build_managed_maintenance(
        RepositoryKind::ClusterRepository,
        "hetzner",
        "kopia-system",
        &spec,
        dummy_owner("ClusterRepository", "hetzner"),
        Some("east"),
    );
    assert_eq!(
        m.spec.ownership.owner,
        "kopiur/east/clusterrepository/hetzner"
    );
    assert_eq!(
        m.spec.ownership.owner_aliases,
        vec!["kopiur/clusterrepository/hetzner"]
    );
}

#[test]
fn bootstrap_maintenance_owner_plan_suppressed_is_always_none_any_stale_no_aliases() {
    // Suppressed (ReadOnly / disabled / foreign-covered) must NEVER stamp or
    // restamp, regardless of cluster — this is the ReadOnly-clobbers-owner fix.
    for cluster in [None, Some("east")] {
        let (owner, policy, aliases) = bootstrap_maintenance_owner_plan(
            RepositoryKind::Repository,
            "apps",
            "nas",
            cluster,
            true,
        );
        assert_eq!(owner, None, "cluster={cluster:?}");
        assert_eq!(policy, RestampPolicy::AnyStale, "cluster={cluster:?}");
        assert!(aliases.is_empty(), "cluster={cluster:?}");
    }
}

#[test]
fn bootstrap_maintenance_owner_plan_no_cluster_is_any_stale_no_aliases() {
    let (owner, policy, aliases) =
        bootstrap_maintenance_owner_plan(RepositoryKind::Repository, "apps", "nas", None, false);
    assert_eq!(owner.as_deref(), Some("kopiur@kopiur-apps-nas"));
    assert_eq!(policy, RestampPolicy::AnyStale);
    assert!(aliases.is_empty());
}

#[test]
fn bootstrap_maintenance_owner_plan_with_cluster_is_own_formats_only_with_legacy_alias() {
    let (owner, policy, aliases) = bootstrap_maintenance_owner_plan(
        RepositoryKind::Repository,
        "apps",
        "nas",
        Some("east"),
        false,
    );
    assert_eq!(owner.as_deref(), Some("kopiur@kopiur.east.apps.nas"));
    assert_eq!(policy, RestampPolicy::OwnFormatsOnly);
    assert_eq!(aliases, vec!["kopiur@kopiur-apps-nas".to_string()]);
}

/// M6 regression (fix round 1): the in-process create path must stamp the
/// desired owner UNCONDITIONALLY — never defer to `maintenance_restamp_target`
/// with a hardcoded `created: false`, which under `OwnFormatsOnly` (whenever
/// `cluster` is set) would refuse to restamp a freshly-created repo's
/// kopia-assigned ephemeral owner forever. The create-vs-connect distinction
/// is the entire point of this test, exercised across both the cluster-qualified
/// and legacy owner shapes.
#[test]
fn in_process_create_owner_target_covers_the_create_vs_connect_matrix() {
    // created=true stamps the cluster-qualified owner unconditionally.
    let (desired, _, _) = bootstrap_maintenance_owner_plan(
        RepositoryKind::Repository,
        "apps",
        "nas",
        Some("east"),
        false,
    );
    assert_eq!(
        in_process_create_owner_target(true, desired.as_deref()),
        Some("kopiur@kopiur.east.apps.nas")
    );

    // created=true stamps the legacy owner unconditionally when cluster is unset.
    let (desired, _, _) =
        bootstrap_maintenance_owner_plan(RepositoryKind::Repository, "apps", "nas", None, false);
    assert_eq!(
        in_process_create_owner_target(true, desired.as_deref()),
        Some("kopiur@kopiur-apps-nas")
    );

    // created=false (connect-to-existing) always defers to the self-heal path,
    // regardless of cluster.
    for cluster in [None, Some("east")] {
        let (desired, _, _) = bootstrap_maintenance_owner_plan(
            RepositoryKind::Repository,
            "apps",
            "nas",
            cluster,
            false,
        );
        assert_eq!(
            in_process_create_owner_target(false, desired.as_deref()),
            None,
            "cluster={cluster:?}"
        );
    }

    // Suppressed (desired=None) never stamps, regardless of created.
    for created in [true, false] {
        assert_eq!(
            in_process_create_owner_target(created, None),
            None,
            "created={created}"
        );
    }
}

#[test]
fn maintenance_action_covers_the_matrix() {
    use MaintenanceAction::*;
    use MaintenanceRunner::*;
    // enabled, no foreign, placement resolved -> manage.
    assert_eq!(maintenance_action(Operator, false, false, true), Manage);
    assert_eq!(maintenance_action(Operator, false, true, true), Manage);
    // enabled, no foreign, placement UNresolved -> unresolved.
    assert_eq!(
        maintenance_action(Operator, false, false, false),
        Unresolved
    );
    // foreign present -> never manage; remove a stale managed one.
    assert_eq!(maintenance_action(Operator, true, true, true), Unmanage);
    assert_eq!(maintenance_action(Operator, true, false, true), Leave);
    // disabled -> remove managed if any, else leave (never warns/ignores foreign).
    assert_eq!(maintenance_action(NotOperator, false, true, true), Unmanage);
    assert_eq!(maintenance_action(NotOperator, false, false, true), Leave);
    assert_eq!(maintenance_action(NotOperator, true, true, true), Unmanage);
    assert_eq!(maintenance_action(NotOperator, true, false, true), Leave);
    // Behind a kopia server nothing is managed, whatever else is there.
    for (foreign, placed) in [(false, true), (false, false), (true, true), (true, false)] {
        assert_eq!(maintenance_action(Server, foreign, true, placed), Unmanage);
        assert_eq!(maintenance_action(Server, foreign, false, placed), Leave);
    }
}

/// Who runs the maintenance is read through `maintenance_enabled()`, whose default is
/// "nobody here" on a server, not off the raw field, whose default is "on".
#[test]
fn a_kopia_server_runs_its_own_maintenance() {
    use crate::repository::tests::fixtures;
    use kopiur_api::repository::AnyRepository;
    use serde_json::json;
    let server = json!({ "kopiaServer": { "url": "https://kopia", "login": {
        "username": "u", "hostname": "h", "passwordSecretRef": { "name": "l" } } } });
    let of = |spec| {
        let repo = fixtures::namespaced(spec, json!({}));
        MaintenanceRunner::of(AnyRepository::from(&repo))
    };
    assert_eq!(
        of(json!({ "backend": server, "encryption": null })),
        MaintenanceRunner::Server
    );
    assert_eq!(of(json!({})), MaintenanceRunner::Operator);
    assert_eq!(
        of(json!({ "maintenance": { "enabled": false } })),
        MaintenanceRunner::NotOperator
    );
    // A spec nobody can read is not a server.
    assert_eq!(
        of(json!({ "encryption": null })),
        MaintenanceRunner::Operator
    );

    let (status, reason, message, warn) =
        maintenance_condition(&MaintenanceCoverage::ManagedByServer, "Repository", "nas");
    assert_eq!((status, reason, warn), (false, "ManagedByServer", false));
    assert!(message.contains("kopia maintenance info"), "{message}");
}
