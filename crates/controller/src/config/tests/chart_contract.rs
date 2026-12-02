use super::*;

// --- the chart argv contract: deployment.tpl has stamped these args since
// v0.1 (a strict parser that rejected them would crash-loop every deployed
// controller on upgrade) — and they now DO something, so the resolved
// semantics are pinned here too. ---

#[test]
#[serial]
fn chart_stamped_args_resolve_cluster_install() {
    let cfg = parse(&[
        "--leader-elect=true",
        "--cluster-scope",
        "--operator-namespace",
        "kopiur-system",
    ])
    .resolve()
    .expect("cluster-install argv must resolve");
    assert_eq!(cfg.watch_scope, WatchScope::Cluster);
    assert_eq!(
        cfg.leader_election,
        Some(LeaderElection {
            lease_name: DEFAULT_LEASE_NAME.to_string(),
            namespace: "kopiur-system".to_string(),
            timings: LeaseTimings::default(),
        })
    );
}

#[test]
#[serial]
fn chart_stamped_args_resolve_namespaced_install() {
    let cfg = parse(&["--leader-elect=false", "--namespace=kopiur-system"])
        .resolve()
        .expect("namespaced-install argv must resolve");
    assert_eq!(
        cfg.watch_scope,
        WatchScope::Namespaced("kopiur-system".to_string())
    );
    assert_eq!(cfg.leader_election, None);
}

#[test]
#[serial]
fn cluster_scope_and_namespace_conflict_at_parse_time() {
    // The chart renders exactly one of the two; passing both by hand is a
    // contradiction the parser must reject, not resolve by precedence.
    ControllerArgs::try_parse_from([
        "kopiur-controller",
        "--cluster-scope",
        "--namespace=kopiur-system",
    ])
    .expect_err("--cluster-scope with --namespace must be rejected");
}

#[test]
#[serial]
fn leader_election_without_a_namespace_fails_actionably() {
    let err = parse(&["--leader-elect=true"])
        .resolve()
        .expect_err("leader election must not guess a Lease namespace");
    let msg = err.to_string();
    assert!(msg.contains("KOPIUR_NAMESPACE"), "{msg}");
    assert!(msg.contains("Lease"), "{msg}");
    assert!(msg.contains("disable leader election"), "{msg}");
}

#[test]
#[serial]
fn lease_name_flag_overrides_the_default() {
    let cfg = parse(&[
        "--leader-elect",
        "--operator-namespace=ns1",
        "--lease-name=myrelease-kopiur",
    ])
    .resolve()
    .expect("must resolve");
    assert_eq!(
        cfg.leader_election.expect("elected").lease_name,
        "myrelease-kopiur"
    );
}

// --- empty-string filtering: the chart may render an env var as "" and
// that has always meant "unset" (lib.rs used `.filter(|s| !s.is_empty())`).
// clap treats an empty env value as present, so resolve() must filter. ---

#[test]
#[serial]
fn empty_values_mean_unset() {
    let cfg = resolve(&[
        "--mover-image=",
        "--mover-service-account=",
        "--mover-clusterrole=",
        "--mover-role-kind=",
        "--operator-namespace=",
        "--kopia-cache-dir=",
        "--webhook-secret-name=",
        "--webhook-service-name=",
        "--webhook-validating-config=",
        "--webhook-mutating-config=",
        "--namespace=",
        "--lease-name=",
        "--max-concurrent-delete-jobs=",
    ]);
    assert_eq!(cfg.mover_image, crate::jobs::DEFAULT_MOVER_IMAGE);
    assert!(!cfg.mover_image_overridden);
    assert_eq!(cfg.mover_service_account, None);
    assert_eq!(cfg.mover_clusterrole, DEFAULT_MOVER_NAME);
    assert_eq!(cfg.mover_role_kind, RoleKind::ClusterRole);
    assert_eq!(cfg.operator_namespace, None);
    assert_eq!(cfg.kopia_cache_dir, None);
    assert_eq!(cfg.webhook_secret_name, DEFAULT_WEBHOOK_SECRET_NAME);
    assert_eq!(cfg.webhook_service_name, DEFAULT_WEBHOOK_SECRET_NAME);
    assert_eq!(cfg.webhook_validating_config, None);
    assert_eq!(cfg.webhook_mutating_config, None);
    // An empty --namespace means "no narrowing", not Namespaced("").
    assert_eq!(cfg.watch_scope, WatchScope::Cluster);
    assert_eq!(cfg.max_concurrent_delete_jobs, None);
}

#[test]
#[serial]
fn webhook_service_name_falls_back_to_the_secret_name() {
    let cfg = resolve(&["--webhook-secret-name", "custom-tls"]);
    assert_eq!(cfg.webhook_service_name, "custom-tls");
}

#[test]
#[serial]
fn role_kind_rejects_garbage_with_an_actionable_message() {
    let err = parse(&["--mover-role-kind", "SuperRole"])
        .resolve()
        .expect_err("garbage role kind must not silently default");
    let msg = err.to_string();
    // What: which var, what value. Why: not a valid kind. Fix: the two
    // valid values plus how to get back to the default.
    assert!(msg.contains("KOPIUR_MOVER_ROLE_KIND='SuperRole'"), "{msg}");
    assert!(msg.contains("ClusterRole"), "{msg}");
    assert!(msg.contains("Role (namespaced install)"), "{msg}");
    assert!(msg.contains("unset it to use the default"), "{msg}");
}
