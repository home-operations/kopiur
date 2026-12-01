use super::*;

#[test]
fn pod_startup_deadline_defaults_to_five_minutes() {
    // The contract every reconciler relies on: unset → 5 minutes. Pinned so a careless
    // change to the constant fails a test rather than silently shifting every mover's
    // fail-fast window.
    assert_eq!(DEFAULT_POD_STARTUP_DEADLINE_SECONDS, 300);
    // No failurePolicy at all → default.
    assert_eq!(pod_startup_deadline_seconds(None), 300);
    // failurePolicy present but field unset → default.
    let fp_unset = FailurePolicy {
        backoff_limit: Some(2),
        ..Default::default()
    };
    assert_eq!(pod_startup_deadline_seconds(Some(&fp_unset)), 300);
    // Explicit value wins.
    let fp_set = FailurePolicy {
        pod_startup_deadline_seconds: Some(900),
        ..Default::default()
    };
    assert_eq!(pod_startup_deadline_seconds(Some(&fp_set)), 900);
}

#[test]
fn pod_security_context_merges_fsgroup_from_defaults_with_recipe() {
    let defaults = MoverDefaults {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(568),
            fs_group_change_policy: Some("OnRootMismatch".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let recipe_psc = PodSecurityContext {
        run_as_user: Some(1000),
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), None, Some(&recipe_psc), None, None, None);
    let psc = m.pod_security_context.unwrap();
    assert_eq!(psc.fs_group, Some(568)); // from defaults
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );
    assert_eq!(psc.run_as_user, Some(1000)); // from recipe
}

#[test]
fn resources_merge_per_key_with_recipe_winning() {
    use std::collections::BTreeMap;
    let defaults = MoverDefaults {
        resources: Some(ResourceRequirements {
            requests: Some(BTreeMap::from([
                ("cpu".to_string(), Quantity("100m".into())),
                ("memory".to_string(), Quantity("128Mi".into())),
            ])),
            ..Default::default()
        }),
        ..Default::default()
    };
    let recipe_res = ResourceRequirements {
        requests: Some(BTreeMap::from([(
            "cpu".to_string(),
            Quantity("500m".into()),
        )])),
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), None, None, Some(&recipe_res), None, None);
    let req = m.resources.unwrap().requests.unwrap();
    assert_eq!(req["cpu"].0, "500m"); // recipe wins
    assert_eq!(req["memory"].0, "128Mi"); // defaults fills
}

#[test]
fn privileged_gate_fires_on_merged_root_from_defaults_but_not_benign() {
    // moverDefaults setting runAsUser:0 produces a privileged merged context even
    // with no recipe override — the gate must see the merged result.
    let root_defaults = MoverDefaults {
        security_context: Some(SecurityContext {
            run_as_user: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    let m = resolve_mover(Some(&root_defaults), None, None, None, None, None);
    assert!(requires_privilege_resolved(
        Some(&m.security_context),
        m.pod_security_context.as_ref(),
        None
    ));

    // A benign merge (hardened base only) must NOT trip the gate.
    let benign = resolve_mover(None, None, None, None, None, None);
    assert!(!requires_privilege_resolved(
        Some(&benign.security_context),
        benign.pod_security_context.as_ref(),
        None
    ));
}

#[test]
fn mover_defaults_flows_cache_node_selector_and_ttl() {
    let defaults = MoverDefaults {
        cache: Some(CacheDefaults {
            capacity: Some("10Gi".into()),
            ..Default::default()
        }),
        node_selector: Some(std::collections::BTreeMap::from([(
            "disktype".to_string(),
            "ssd".to_string(),
        )])),
        ttl_seconds_after_finished: Some(3600),
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), None, None, None, None, None);
    assert_eq!(m.cache.unwrap().capacity.as_deref(), Some("10Gi"));
    assert_eq!(m.node_selector.unwrap()["disktype"], "ssd");
    assert_eq!(m.ttl_seconds_after_finished, Some(3600));
}

// --- RWO multi-attach: sourceColocation flows from moverDefaults, defaults to Auto ---

#[test]
fn source_colocation_defaults_to_auto_when_unset() {
    // No moverDefaults at all → Auto (the bug-fixing default).
    let none = resolve_mover(None, None, None, None, None, None);
    assert_eq!(none.source_colocation, SourceColocationMode::Auto);
    // moverDefaults present but sourceColocation unset → still Auto.
    let defaults = MoverDefaults {
        node_selector: Some(std::collections::BTreeMap::from([(
            "disktype".to_string(),
            "ssd".to_string(),
        )])),
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), None, None, None, None, None);
    assert_eq!(m.source_colocation, SourceColocationMode::Auto);
}

#[test]
fn source_colocation_mode_flows_from_defaults() {
    let defaults = MoverDefaults {
        source_colocation: Some(SourceColocation {
            mode: Some(SourceColocationMode::Disabled),
        }),
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), None, None, None, None, None);
    assert_eq!(m.source_colocation, SourceColocationMode::Disabled);
}

#[test]
fn source_colocation_parses_the_cluster_way() {
    // YAML → serde_json::Value → typed (the cluster's path), never YAML direct.
    let defaults: MoverDefaults = crate::testutil::from_yaml(
        r#"
            sourceColocation:
              mode: Required
            "#,
    );
    assert_eq!(
        defaults.source_colocation,
        Some(SourceColocation {
            mode: Some(SourceColocationMode::Required),
        })
    );
    // An empty sub-object resolves to Auto (mode unset).
    let bare: MoverDefaults = crate::testutil::from_yaml(
        r#"
            sourceColocation: {}
            "#,
    );
    assert_eq!(
        resolve_mover(Some(&bare), None, None, None, None, None).source_colocation,
        SourceColocationMode::Auto,
    );
}

#[test]
fn inherit_security_context_from_parses_both_variants_the_cluster_way() {
    // Externally tagged: { workloadSelector: {...} } vs { pvcConsumer: {...} }, parsed via
    // YAML → serde_json::Value → typed (never YAML straight into a typed value).
    let selector: MoverSpec = crate::testutil::from_yaml(
        r#"
            inheritSecurityContextFrom:
              workloadSelector:
                podSelector:
                  matchLabels:
                    app: pg
                container: postgres
            "#,
    );
    match selector.inherit_security_context_from {
        Some(InheritSecurityContextFrom::WorkloadSelector(s)) => {
            assert_eq!(s.container.as_deref(), Some("postgres"));
        }
        other => panic!("expected WorkloadSelector, got {other:?}"),
    }

    let consumer: MoverSpec = crate::testutil::from_yaml(
        r#"
            inheritSecurityContextFrom:
              pvcConsumer: {}
            "#,
    );
    assert!(matches!(
        consumer.inherit_security_context_from,
        Some(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit { container: None }
        )),
    ));

    let consumer_named: MoverSpec = crate::testutil::from_yaml(
        r#"
            inheritSecurityContextFrom:
              pvcConsumer:
                container: app
            "#,
    );
    assert!(matches!(
        consumer_named.inherit_security_context_from,
        Some(InheritSecurityContextFrom::PvcConsumer(PvcConsumerInherit { container }))
            if container.as_deref() == Some("app"),
    ));
}

#[test]
fn inherit_security_context_from_snapshot_variant_parses_the_cluster_way() {
    // Externally tagged `{ snapshot: {} }` — the restore-only mode that inherits the
    // identity RECORDED on the backup (`kopiur-meta` / `Snapshot.status.recorded`)
    // instead of reading a live pod.
    let snap: MoverSpec = crate::testutil::from_yaml(
        r#"
            inheritSecurityContextFrom:
              snapshot: {}
            "#,
    );
    assert!(matches!(
        snap.inherit_security_context_from,
        Some(InheritSecurityContextFrom::Snapshot(SnapshotInherit {})),
    ));
    // Round-trips through the cluster wire shape.
    let json = serde_json::to_value(&snap).unwrap();
    assert!(json["inheritSecurityContextFrom"]["snapshot"].is_object());
    let back: MoverSpec = serde_json::from_value(json).unwrap();
    assert_eq!(snap, back);

    // The YAML footgun: `snapshot:` (null) is NOT the empty sub-object — serde
    // rejects it rather than guessing. Doc examples must write `snapshot: {}`.
    let null_value: serde_json::Value =
        serde_saphyr::from_str("inheritSecurityContextFrom:\n  snapshot:\n").unwrap();
    assert!(
        serde_json::from_value::<MoverSpec>(null_value).is_err(),
        "a null `snapshot:` must be rejected, not silently treated as `snapshot: {{}}`"
    );
}

// --- §12 mover Job TTL precedence (recipe over default over built-in) ---

#[test]
fn ttl_precedence_recipe_over_default_over_builtin() {
    // Built-in default when neither sets one (so finished Jobs always self-GC).
    let none = resolve_mover(None, None, None, None, None, None);
    assert_eq!(
        none.ttl_seconds_after_finished,
        Some(DEFAULT_JOB_TTL_SECONDS)
    );

    // moverDefaults sets it → used when the recipe doesn't override.
    let defaults = MoverDefaults {
        ttl_seconds_after_finished: Some(7200),
        ..Default::default()
    };
    let from_default = resolve_mover(Some(&defaults), None, None, None, None, None);
    assert_eq!(from_default.ttl_seconds_after_finished, Some(7200));

    // Recipe override wins over the repo default.
    let from_recipe = resolve_mover(Some(&defaults), None, None, None, None, Some(900));
    assert_eq!(from_recipe.ttl_seconds_after_finished, Some(900));

    // Recipe override alone (no repo default) also wins over the built-in.
    let recipe_only = resolve_mover(None, None, None, None, None, Some(120));
    assert_eq!(recipe_only.ttl_seconds_after_finished, Some(120));
}

// --- §13(e) throttle flows from moverDefaults into ResolvedMover ---

#[test]
fn resolve_mover_carries_throttle_from_defaults() {
    let defaults = MoverDefaults {
        throttle: Some(Throttle {
            upload_bytes_per_second: Some(10_000_000),
            download_bytes_per_second: None,
            read_ops_per_second: Some(50),
            write_ops_per_second: None,
        }),
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), None, None, None, None, None);
    let t = m.throttle.expect("throttle");
    assert_eq!(t.upload_bytes_per_second, Some(10_000_000));
    assert_eq!(t.read_ops_per_second, Some(50));
    // Absent on a repo with no throttle.
    assert!(
        resolve_mover(None, None, None, None, None, None)
            .throttle
            .is_none()
    );
}

// --- moverDefaults podLabels/podAnnotations passthrough ---

#[test]
fn resolve_mover_passes_pod_metadata_through_from_defaults() {
    use std::collections::BTreeMap;

    // Absent on the repository → absent on the resolved mover (no empty maps that
    // would render as `labels: {}` on every pod template).
    let bare = resolve_mover(None, None, None, None, None, None);
    assert!(bare.pod_labels.is_none());
    assert!(bare.pod_annotations.is_none());

    let labels = BTreeMap::from([(
        "kueue.x-k8s.io/queue-name".to_string(),
        "backups".to_string(),
    )]);
    let annotations =
        BTreeMap::from([("sidecar.istio.io/inject".to_string(), "false".to_string())]);
    let defaults = MoverDefaults {
        pod_labels: Some(labels.clone()),
        pod_annotations: Some(annotations.clone()),
        ..Default::default()
    };
    // moverDefaults-only, like node_selector/tolerations/affinity: there is no
    // recipe layer for these, so the repository's values pass through verbatim.
    let m = resolve_mover(Some(&defaults), None, None, None, None, None);
    assert_eq!(m.pod_labels.as_ref(), Some(&labels));
    assert_eq!(m.pod_annotations.as_ref(), Some(&annotations));

    // Setting one leaves the other absent.
    let only_labels = MoverDefaults {
        pod_labels: Some(labels.clone()),
        ..Default::default()
    };
    let m = resolve_mover(Some(&only_labels), None, None, None, None, None);
    assert_eq!(m.pod_labels.as_ref(), Some(&labels));
    assert!(m.pod_annotations.is_none());
}
