use super::*;

/// The pod-level securityContext of the server Deployment, for assertions.
fn pod_sec_ctx(dep: &Deployment) -> PodSecurityContext {
    dep.spec
        .as_ref()
        .unwrap()
        .template
        .spec
        .as_ref()
        .unwrap()
        .security_context
        .clone()
        .expect("server pod carries a pod-level securityContext")
}

#[test]
fn server_pod_carries_hardened_fsgroup_by_default() {
    // Regression: the server pod used to have NO pod-level securityContext, so
    // it could carry neither fsGroup nor supplementalGroups. It now matches the
    // mover's hardened pod base out of the box.
    let dep = build_server_deployment(&inputs("ns", gen_auth()));
    let psc = pod_sec_ctx(&dep);
    assert_eq!(psc.fs_group, Some(kopiur_api::common::MOVER_NONROOT_ID));
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );
    assert!(
        psc.supplemental_groups.is_none(),
        "no supplemental groups unless configured"
    );
}

#[test]
fn server_pod_carries_the_mover_image_pull_secrets_only_when_set() {
    // #579: the kopia server runs the mover image, so a private-registry mover
    // needs the same imagePullSecrets on the server pod.
    let dep = build_server_deployment(&inputs("ns", gen_auth()));
    assert_eq!(
        dep.spec.unwrap().template.spec.unwrap().image_pull_secrets,
        None,
        "no pull secrets → no imagePullSecrets key"
    );

    let secrets = crate::jobs::parse_image_pull_secrets("regcred");
    let mut i = inputs("ns", gen_auth());
    i.image_pull_secrets = &secrets;
    let dep = build_server_deployment(&i);
    let refs = dep
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .image_pull_secrets
        .expect("imagePullSecrets rendered");
    assert_eq!(
        refs.into_iter().map(|r| r.name).collect::<Vec<_>>(),
        vec!["regcred"]
    );
}

#[test]
fn server_pod_security_context_supplemental_groups_merge_over_hardened() {
    // The NFS-shared-group path: an explicit supplementalGroups is overlaid on
    // the hardened base, and the hardened fsGroup survives (field-wise merge).
    let mut i = inputs("ns", gen_auth());
    i.pod_security_context = Some(PodSecurityContext {
        supplemental_groups: Some(vec![3001]),
        ..Default::default()
    });
    let dep = build_server_deployment(&i);
    let psc = pod_sec_ctx(&dep);
    assert_eq!(psc.supplemental_groups.as_deref(), Some(&[3001i64][..]));
    // Hardened base is preserved through the merge.
    assert_eq!(psc.fs_group, Some(kopiur_api::common::MOVER_NONROOT_ID));
    assert_eq!(
        psc.fs_group_change_policy.as_deref(),
        Some("OnRootMismatch")
    );
}

#[test]
fn server_pod_security_context_override_wins_over_hardened_fsgroup() {
    // An explicit fsGroup/runAsUser in the override beats the hardened default,
    // while the container securityContext stays independent (its own resolution).
    let mut i = inputs("ns", gen_auth());
    i.pod_security_context = Some(PodSecurityContext {
        fs_group: Some(3001),
        run_as_user: Some(3001),
        ..Default::default()
    });
    let dep = build_server_deployment(&i);
    let psc = pod_sec_ctx(&dep);
    assert_eq!(psc.fs_group, Some(3001));
    assert_eq!(psc.run_as_user, Some(3001));
    // Container securityContext is still the hardened default (not the pod one).
    let container = &dep.spec.unwrap().template.spec.unwrap().containers[0];
    let csc = container.security_context.as_ref().unwrap();
    assert_eq!(csc.run_as_non_root, Some(true));
    assert_eq!(csc.run_as_user, None);
}

#[test]
fn service_selector_matches_deployment_and_carries_type_and_annotations() {
    let mut i = inputs("ns", gen_auth());
    i.service_type = "LoadBalancer";
    i.service_annotations =
        BTreeMap::from([("io.cilium/lb-ipam-ips".to_string(), "10.0.0.5".to_string())]);
    let svc = build_server_service(&i);
    let spec = svc.spec.unwrap();
    assert_eq!(spec.type_.as_deref(), Some("LoadBalancer"));
    assert_eq!(spec.selector, Some(selector_labels("nas")));
    assert_eq!(spec.ports.unwrap()[0].port, 51515);
    assert_eq!(
        svc.metadata.annotations.unwrap()["io.cilium/lb-ipam-ips"],
        "10.0.0.5"
    );
}
