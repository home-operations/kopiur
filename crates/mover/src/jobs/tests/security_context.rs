//! The hardened default security context and its container / pod
//! overrides.

use super::*;

#[test]
fn job_uses_hardened_security_context_by_default() {
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let sc = job.spec.unwrap().template.spec.unwrap().containers[0]
        .security_context
        .clone()
        .unwrap();
    assert_eq!(sc.run_as_non_root, Some(true));
    assert_eq!(sc.allow_privilege_escalation, Some(false));
    assert_eq!(
        sc.capabilities.unwrap().drop.unwrap(),
        vec!["ALL".to_string()]
    );
    assert_eq!(sc.seccomp_profile.unwrap().type_, "RuntimeDefault");
}

#[test]
fn job_applies_container_security_context_override() {
    // build_job applies the resolved container securityContext verbatim — the
    // hardened ⊂ moverDefaults ⊂ recipe merge already ran upstream in
    // `resolve_mover`, so whatever the controller passes is what the mover runs.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.security_context = SecurityContext {
        run_as_user: Some(1000),
        run_as_group: Some(1000),
        run_as_non_root: Some(true),
        ..Default::default()
    };
    let job = build_job(&i).unwrap();
    let sc = job.spec.unwrap().template.spec.unwrap().containers[0]
        .security_context
        .clone()
        .unwrap();
    assert_eq!(sc.run_as_user, Some(1000));
    assert_eq!(sc.run_as_group, Some(1000));
}

#[test]
fn job_applies_container_and_pod_security_contexts_together() {
    // Container securityContext (who runs) AND pod securityContext (fsGroup, so a
    // fresh volume is writable) both land on the mover pod, independently.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.security_context = SecurityContext {
        run_as_user: Some(1000),
        ..Default::default()
    };
    i.pod_security_context = Some(PodSecurityContext {
        fs_group: Some(1000),
        fs_group_change_policy: Some("OnRootMismatch".to_string()),
        ..Default::default()
    });
    let pod = build_job(&i).unwrap().spec.unwrap().template.spec.unwrap();
    assert_eq!(
        pod.containers[0]
            .security_context
            .as_ref()
            .unwrap()
            .run_as_user,
        Some(1000)
    );
    let psc = pod.security_context.unwrap();
    assert_eq!(psc.fs_group, Some(1000));
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );
}

#[test]
fn pod_security_context_flows_to_the_mover_pod() {
    // Default: no pod-level securityContext on the mover pod (minimal spec).
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert!(
        job.spec
            .as_ref()
            .and_then(|s| s.template.spec.as_ref())
            .and_then(|p| p.security_context.as_ref())
            .is_none(),
        "no pod_security_context input → no pod-level securityContext"
    );

    // Set: fsGroup reaches the pod template's PodSecurityContext.
    let mut i = inputs(&ws, JobLimits::default());
    i.pod_security_context = Some(PodSecurityContext {
        fs_group: Some(1000),
        ..Default::default()
    });
    let job = build_job(&i).unwrap();
    let psc = job
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .security_context
        .expect("pod securityContext");
    assert_eq!(psc.fs_group, Some(1000));
}
