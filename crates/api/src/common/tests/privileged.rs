use super::*;

// --- privileged-mover detection (ADR §4.11/§G16, namespace-gated). ---

fn mover_with(sc: Option<SecurityContext>, privileged_mode: Option<bool>) -> MoverSpec {
    MoverSpec {
        security_context: sc,
        privileged_mode,
        ..Default::default()
    }
}

#[test]
fn default_mover_is_unprivileged() {
    assert!(!MoverSpec::default().requires_privilege());
    // A benign securityContext (non-root, no escalation) is not privileged.
    let benign = SecurityContext {
        run_as_user: Some(1000),
        run_as_non_root: Some(true),
        allow_privilege_escalation: Some(false),
        ..Default::default()
    };
    assert!(!mover_with(Some(benign), None).requires_privilege());
}

#[test]
fn run_as_root_requires_privilege() {
    // The trilium-rain case: mover.securityContext.runAsUser: 0.
    let root = SecurityContext {
        run_as_user: Some(0),
        ..Default::default()
    };
    assert!(mover_with(Some(root), None).requires_privilege());
}

#[test]
fn privileged_flag_and_escalation_and_caps_and_nonroot_false_all_count() {
    let priv_ctx = SecurityContext {
        privileged: Some(true),
        ..Default::default()
    };
    assert!(mover_with(Some(priv_ctx), None).requires_privilege());

    let escalate = SecurityContext {
        allow_privilege_escalation: Some(true),
        ..Default::default()
    };
    assert!(mover_with(Some(escalate), None).requires_privilege());

    let caps = SecurityContext {
        capabilities: Some(Capabilities {
            add: Some(vec!["SYS_ADMIN".into()]),
            drop: None,
        }),
        ..Default::default()
    };
    assert!(mover_with(Some(caps), None).requires_privilege());

    let nonroot_false = SecurityContext {
        run_as_non_root: Some(false),
        ..Default::default()
    };
    assert!(mover_with(Some(nonroot_false), None).requires_privilege());
}

#[test]
fn privileged_mode_flag_alone_requires_privilege() {
    assert!(mover_with(None, Some(true)).requires_privilege());
    assert!(!mover_with(None, Some(false)).requires_privilege());
}

#[test]
fn empty_added_capabilities_is_not_privileged() {
    let caps = SecurityContext {
        capabilities: Some(Capabilities {
            add: Some(vec![]),
            drop: Some(vec!["ALL".into()]),
        }),
        ..Default::default()
    };
    assert!(!mover_with(Some(caps), None).requires_privilege());
}

#[test]
fn pod_level_fsgroup_is_not_privileged_but_pod_level_root_is() {
    // fsGroup (the headline use) is NOT elevation — an unprivileged mover with
    // fsGroup must run without a namespace opt-in.
    let fsgroup = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!fsgroup.requires_privilege());

    // ...but a pod-level runAsUser: 0 / runAsNonRoot: false IS gated, so it can't
    // slip past the container-only check.
    let pod_root = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            run_as_user: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(pod_root.requires_privilege());
    let pod_nonroot_false = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            run_as_non_root: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(pod_nonroot_false.requires_privilege());
}

#[test]
fn requires_privilege_resolved_covers_the_gate_inputs() {
    let root = SecurityContext {
        run_as_user: Some(0),
        ..Default::default()
    };
    let benign = SecurityContext {
        run_as_user: Some(1000),
        run_as_non_root: Some(true),
        ..Default::default()
    };
    let fsgroup = PodSecurityContext {
        fs_group: Some(1000),
        ..Default::default()
    };
    let pod_root = PodSecurityContext {
        run_as_user: Some(0),
        ..Default::default()
    };

    // Nothing set → not privileged.
    assert!(!requires_privilege_resolved(None, None, None));
    // Benign container + fsGroup pod context → still not privileged.
    assert!(!requires_privilege_resolved(
        Some(&benign),
        Some(&fsgroup),
        None
    ));
    // An (e.g. inherited) root CONTAINER context → privileged.
    assert!(requires_privilege_resolved(Some(&root), None, None));
    // A root POD context with a benign container → privileged (can't slip past).
    assert!(requires_privilege_resolved(
        Some(&benign),
        Some(&pod_root),
        None
    ));
    // privilegedMode alone → privileged.
    assert!(requires_privilege_resolved(None, None, Some(true)));
    // The pure helpers agree.
    assert!(security_context_is_elevated(&root));
    assert!(!security_context_is_elevated(&benign));
    assert!(pod_security_context_is_elevated(&pod_root));
    assert!(!pod_security_context_is_elevated(&fsgroup));
}
