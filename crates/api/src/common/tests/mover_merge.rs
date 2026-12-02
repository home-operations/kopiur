use super::*;

// --- moverDefaults field-wise merge (ADR-0004 §1/§2) ---

#[test]
fn resolve_mover_with_no_layers_is_the_hardened_default() {
    let m = resolve_mover(None, None, None, None, None, None);
    let sc = m.security_context;
    assert_eq!(sc.run_as_non_root, Some(true));
    assert_eq!(sc.allow_privilege_escalation, Some(false));
    assert_eq!(sc.capabilities.unwrap().drop.unwrap(), vec!["ALL"]);
    assert_eq!(sc.seccomp_profile.unwrap().type_, "RuntimeDefault");
    // The pod context is now hardened too (not None): fsGroup matches the mover
    // image's nonroot gid so the cache is writable on PVC-backed storage, with
    // OnRootMismatch so an already-correct volume isn't re-chowned every run.
    let psc = m
        .pod_security_context
        .expect("hardened pod context is always present");
    assert_eq!(psc.fs_group, Some(MOVER_NONROOT_ID));
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );
    assert!(m.resources.is_none());
    assert!(m.cache.is_none());
}

#[test]
fn recipe_or_defaults_can_override_the_hardened_fsgroup() {
    // The hardened fsGroup is a floor, not a ceiling: a moverDefaults fsGroup wins
    // over it, and a recipe fsGroup wins over moverDefaults — while unset pod
    // fields (here fsGroupChangePolicy) keep the hardened default. This is what
    // lets a restore own files as the app's UID/GID.
    let defaults = MoverDefaults {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let recipe_psc = PodSecurityContext {
        fs_group: Some(3000),
        run_as_user: Some(3000),
        ..Default::default()
    };

    // moverDefaults overrides the hardened fsGroup; change policy still inherited.
    let only_defaults = resolve_mover(Some(&defaults), None, None, None, None, None);
    let psc = only_defaults.pod_security_context.unwrap();
    assert_eq!(psc.fs_group, Some(1000));
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );

    // recipe wins over moverDefaults, which wins over hardened.
    let m = resolve_mover(Some(&defaults), None, Some(&recipe_psc), None, None, None);
    let psc = m.pod_security_context.unwrap();
    assert_eq!(psc.fs_group, Some(3000), "recipe fsGroup must win");
    assert_eq!(psc.run_as_user, Some(3000));
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );
}

#[test]
fn recipe_partial_override_only_tightens_keeping_hardening() {
    // The de-hardening bug ADR-0004 §2 cites: a recipe that sets only runAsUser
    // must NOT wipe the hardened drop:[ALL]/seccomp/escalation defaults.
    let recipe = SecurityContext {
        run_as_user: Some(1000),
        ..Default::default()
    };
    let m = resolve_mover(None, Some(&recipe), None, None, None, None);
    let sc = m.security_context;
    assert_eq!(sc.run_as_user, Some(1000)); // recipe wins
    assert_eq!(sc.run_as_non_root, Some(true)); // hardened preserved
    assert_eq!(sc.allow_privilege_escalation, Some(false)); // hardened preserved
    assert_eq!(sc.capabilities.unwrap().drop.unwrap(), vec!["ALL"]); // never lost
    assert_eq!(sc.seccomp_profile.unwrap().type_, "RuntimeDefault");
}

#[test]
fn three_layer_precedence_hardened_then_defaults_then_recipe() {
    let defaults = MoverDefaults {
        security_context: Some(SecurityContext {
            run_as_group: Some(568),
            run_as_user: Some(568),
            ..Default::default()
        }),
        ..Default::default()
    };
    let recipe = SecurityContext {
        run_as_user: Some(1000), // recipe overrides the moverDefaults runAsUser
        ..Default::default()
    };
    let m = resolve_mover(Some(&defaults), Some(&recipe), None, None, None, None);
    let sc = m.security_context;
    assert_eq!(sc.run_as_user, Some(1000)); // recipe wins over defaults
    assert_eq!(sc.run_as_group, Some(568)); // from moverDefaults
    assert_eq!(sc.run_as_non_root, Some(true)); // from hardened base
    assert_eq!(sc.capabilities.unwrap().drop.unwrap(), vec!["ALL"]);
}

#[test]
fn add_only_capabilities_override_keeps_hardened_drop_all() {
    // Deep-merge: a recipe adding NET_BIND_SERVICE (with no `drop`) must keep the
    // hardened drop:[ALL] (the precise bug ADR-0004 §2 calls out).
    let recipe = SecurityContext {
        capabilities: Some(Capabilities {
            add: Some(vec!["NET_BIND_SERVICE".into()]),
            drop: None,
        }),
        ..Default::default()
    };
    let m = resolve_mover(None, Some(&recipe), None, None, None, None);
    let caps = m.security_context.capabilities.unwrap();
    assert_eq!(caps.add.unwrap(), vec!["NET_BIND_SERVICE"]);
    assert_eq!(caps.drop.unwrap(), vec!["ALL"]); // hardened drop survives
}

#[test]
fn inherited_root_uid_clears_hardened_run_as_non_root() {
    // The production wedge: inheritSecurityContextFrom copies `runAsUser: 0` off a
    // root workload (matrix/synapse, mssql). Merged under the hardened base it would
    // be `{ runAsNonRoot: true, runAsUser: 0 }` — which the kubelet rejects, parking
    // the pod in CreateContainerConfigError forever. resolve_mover must normalize it
    // to a VALID root context so the mover can run (gated by the privileged check).
    let inherited = SecurityContext {
        run_as_user: Some(0),
        run_as_group: Some(0),
        ..Default::default()
    };
    let m = resolve_mover(None, Some(&inherited), None, None, None, None);
    let sc = m.security_context;
    assert_eq!(sc.run_as_user, Some(0), "inherited root UID preserved");
    assert_eq!(
        sc.run_as_non_root,
        Some(false),
        "the contradictory runAsNonRoot:true MUST be cleared for a root UID"
    );
    // The hardened tightening is still intact — this is a *valid* root mover, not a
    // de-hardened one.
    assert_eq!(sc.allow_privilege_escalation, Some(false));
    assert_eq!(sc.capabilities.unwrap().drop.unwrap(), vec!["ALL"]);
    // And it is still recognized as elevated → the privileged-mover gate applies.
    assert!(super::security_context_is_elevated(&SecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(false),
        ..Default::default()
    }));
}

#[test]
fn pod_level_root_uid_clears_container_run_as_non_root() {
    // The cross-level case: the inherited *pod* context sets `runAsUser: 0` while the
    // container keeps the hardened `runAsNonRoot: true`. The kubelet's effective UID
    // is `container.runAsUser ?? pod.runAsUser`, so this is the same contradiction —
    // normalization must clear runAsNonRoot at the container level too.
    let inherited_psc = PodSecurityContext {
        run_as_user: Some(0),
        ..Default::default()
    };
    let m = resolve_mover(None, None, Some(&inherited_psc), None, None, None);
    assert_eq!(
        m.security_context.run_as_non_root,
        Some(false),
        "pod-level root UID must clear the container's hardened runAsNonRoot:true"
    );
    let psc = m.pod_security_context.unwrap();
    assert_eq!(psc.run_as_user, Some(0));
    // The hardened pod context never set runAsNonRoot, so there is no contradiction to
    // clear at the pod level — it stays unset (valid: the kubelet permits runAsUser:0
    // when runAsNonRoot is not true). What matters is it is never left `Some(true)`.
    assert_ne!(psc.run_as_non_root, Some(true));
}

#[test]
fn nonroot_inherited_uid_keeps_run_as_non_root_true() {
    // The common, non-root inherit (e.g. runAsUser: 2000) is untouched: runAsNonRoot
    // stays true and the contexts remain mutually consistent — no over-normalization.
    let inherited = SecurityContext {
        run_as_user: Some(2000),
        run_as_group: Some(2000),
        run_as_non_root: Some(true),
        ..Default::default()
    };
    let m = resolve_mover(None, Some(&inherited), None, None, None, None);
    assert_eq!(m.security_context.run_as_user, Some(2000));
    assert_eq!(m.security_context.run_as_non_root, Some(true));
}

#[test]
fn resolve_mover_spec_equals_unpacked() {
    let defaults: MoverDefaults = crate::testutil::from_yaml(
        "securityContext: {runAsUser: 1000}\nttlSecondsAfterFinished: 600\n",
    );
    let spec: MoverSpec = crate::testutil::from_yaml(
        r#"
securityContext: {runAsUser: 2000}
podSecurityContext: {fsGroup: 3000}
resources: {limits: {memory: 1Gi}}
cache: {capacity: 2Gi}
ttlSecondsAfterFinished: 120
"#,
    );
    let unpacked = resolve_mover(
        Some(&defaults),
        spec.security_context.as_ref(),
        spec.pod_security_context.as_ref(),
        spec.resources.as_ref(),
        spec.cache.as_ref(),
        spec.ttl_seconds_after_finished,
    );
    assert_eq!(resolve_mover_spec(Some(&defaults), Some(&spec)), unpacked);
    // No mover block: only the hardened base + moverDefaults.
    assert_eq!(
        resolve_mover_spec(Some(&defaults), None),
        resolve_mover(Some(&defaults), None, None, None, None, None)
    );

    // Explicit (effective) contexts replace the spec's own; resources/cache/TTL
    // still come from the spec.
    let sc: SecurityContext = crate::testutil::from_yaml("runAsUser: 4000\n");
    let psc: PodSecurityContext = crate::testutil::from_yaml("fsGroup: 5000\n");
    assert_eq!(
        resolve_mover_spec_with_contexts(Some(&defaults), Some(&spec), Some(&sc), Some(&psc)),
        resolve_mover(
            Some(&defaults),
            Some(&sc),
            Some(&psc),
            spec.resources.as_ref(),
            spec.cache.as_ref(),
            spec.ttl_seconds_after_finished,
        )
    );
    let effective = resolve_mover_spec_with_contexts(Some(&defaults), Some(&spec), Some(&sc), None);
    assert_eq!(effective.security_context.run_as_user, Some(4000));
    assert_eq!(effective.ttl_seconds_after_finished, Some(120));
}
