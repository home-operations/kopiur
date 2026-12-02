use super::*;

/// The exact reported bug, end-to-end through the real merge + assessment: a
/// `pvcConsumer` mover inheriting from a workload whose container securityContext EXISTS
/// but pins no `runAsUser` (its UID comes from the image's `USER` line).
///
/// Inherit "succeeds" — the block is non-empty — but contributes no UID, so the merged
/// mover has none either and runs as the mover image's 65532. The reconciler used to
/// short-circuit this to `SecurityContextCompatible=True` ("matches the workload by
/// construction") without ever asking this engine; the backup then failed with
/// `permission denied`. The engine's answer has always been `Unknown` — it was simply
/// never consulted on the pvcConsumer path.
#[test]
fn inheriting_a_uidless_workload_is_never_compatible() {
    // The workload: hardened container context, no runAsUser at either level.
    let mut w_pod = pod("app-7c9d8f5b6", "app", None, None, "app-data");
    w_pod.spec.as_mut().unwrap().containers[0].security_context = Some(SecurityContext {
        allow_privilege_escalation: Some(false),
        ..Default::default()
    });
    w_pod.spec.as_mut().unwrap().security_context = None;

    // What `inheritSecurityContextFrom` copies off it, through the real merge ladder.
    let inherited_sc = w_pod.spec.as_ref().unwrap().containers[0]
        .security_context
        .clone();
    let inherited_psc = w_pod.spec.as_ref().unwrap().security_context.clone();
    let resolved = crate::common::resolve_mover(
        None,
        inherited_sc.as_ref(),
        inherited_psc.as_ref(),
        None,
        None,
        None,
    );

    let m = mover_identity(
        &resolved.security_context,
        resolved.pod_security_context.as_ref(),
    );
    assert_eq!(
        m.uid, None,
        "inheriting pinned no UID — the mover silently runs as the image's 65532"
    );

    let ids = workload_identities(std::slice::from_ref(&w_pod), "app-data");
    assert!(
        !matches!(
            assess_read_compat(&m, &ids, true),
            MoverReadCompat::Compatible { .. }
        ),
        "must never be Compatible: nothing here proves the mover can read the source"
    );
}

/// The companion: when the workload DOES pin a UID, inheriting it is provably compatible.
/// Guards against over-correcting the fix above into never confirming anything.
#[test]
fn inheriting_a_uid_pinning_workload_is_compatible() {
    let w_pod = pod("app-7c9d8f5b6", "app", Some(1000), None, "app-data");
    let inherited_sc = w_pod.spec.as_ref().unwrap().containers[0]
        .security_context
        .clone();
    let resolved =
        crate::common::resolve_mover(None, inherited_sc.as_ref(), None, None, None, None);
    let m = mover_identity(
        &resolved.security_context,
        resolved.pod_security_context.as_ref(),
    );
    assert_eq!(m.uid, Some(1000));
    assert!(matches!(
        assess_read_compat(
            &m,
            &workload_identities(std::slice::from_ref(&w_pod), "app-data"),
            true
        ),
        MoverReadCompat::Compatible {
            basis: CompatBasis::ExactUidMatch
        }
    ));
}

/// Cause (b): a sidecar-injected pod. `containers.first()` may hand the mover the
/// sidecar's UID while the app writes the files as its own. The whole-namespace writer
/// set catches the mismatch — "matches by construction" never could.
#[test]
fn inheriting_a_sidecars_uid_is_not_compatible_with_the_apps_files() {
    let mut w_pod = pod("app-7c9d8f5b6", "app", Some(1000), None, "app-data");
    // istio-proxy injected ahead of the app container, running as 1337.
    w_pod.spec.as_mut().unwrap().containers.insert(
        0,
        Container {
            name: "istio-proxy".into(),
            security_context: Some(sc(Some(1337), None, Some(true))),
            ..Default::default()
        },
    );
    // The mover inherited the SIDECAR (containers.first()).
    let resolved = crate::common::resolve_mover(
        None,
        Some(&sc(Some(1337), None, Some(true))),
        None,
        None,
        None,
        None,
    );
    let m = mover_identity(
        &resolved.security_context,
        resolved.pod_security_context.as_ref(),
    );
    assert!(
        !matches!(
            assess_read_compat(
                &m,
                &workload_identities(std::slice::from_ref(&w_pod), "app-data"),
                true
            ),
            MoverReadCompat::Compatible { .. }
        ),
        "the app writes as 1000; a 1337 mover is not provably able to read it"
    );
}

/// `container_mounting_claim` exists because `containers.first()` is a coin flip on any
/// pod with an injected sidecar — and inheriting the sidecar's UID yields a mover that
/// cannot read the app's files.
#[test]
fn container_mounting_claim_picks_the_app_over_a_first_listed_sidecar() {
    use k8s_openapi::api::core::v1::VolumeMount;

    let mut p = pod("app-1", "app", Some(1000), None, "app-data");
    // The app container mounts the claim.
    p.spec.as_mut().unwrap().containers[0].volume_mounts = Some(vec![VolumeMount {
        name: "data".into(),
        mount_path: "/data".into(),
        ..Default::default()
    }]);
    // istio-proxy is injected FIRST and mounts nothing of ours.
    p.spec.as_mut().unwrap().containers.insert(
        0,
        Container {
            name: "istio-proxy".into(),
            security_context: Some(sc(Some(1337), None, Some(true))),
            ..Default::default()
        },
    );
    assert_eq!(
        p.spec.as_ref().unwrap().containers.first().unwrap().name,
        "istio-proxy",
        "precondition: the naive pick would take the sidecar"
    );
    let picked = container_mounting_claim(&p, "app-data").expect("the app mounts the claim");
    assert_eq!(picked.name, "app");
    assert_eq!(
        picked.security_context.as_ref().unwrap().run_as_user,
        Some(1000),
        "and it carries the identity that actually wrote the data"
    );
}

#[test]
fn container_mounting_claim_abstains_when_ambiguous_or_absent() {
    use k8s_openapi::api::core::v1::VolumeMount;

    let mount = || {
        Some(vec![VolumeMount {
            name: "data".into(),
            mount_path: "/data".into(),
            ..Default::default()
        }])
    };

    // Nothing mounts the claim -> None (caller keeps its old first-container behavior).
    let p = pod("app-1", "app", Some(1000), None, "app-data");
    assert!(container_mounting_claim(&p, "app-data").is_none());

    // A DIFFERENT claim -> None.
    let mut p = pod("app-1", "app", Some(1000), None, "app-data");
    p.spec.as_mut().unwrap().containers[0].volume_mounts = mount();
    assert!(container_mounting_claim(&p, "other-claim").is_none());

    // TWO containers mount it -> ambiguous, abstain rather than guess.
    let mut p = pod("app-1", "app", Some(1000), None, "app-data");
    p.spec.as_mut().unwrap().containers[0].volume_mounts = mount();
    p.spec.as_mut().unwrap().containers.push(Container {
        name: "sidecar-backup".into(),
        security_context: Some(sc(Some(2000), None, Some(true))),
        volume_mounts: mount(),
        ..Default::default()
    });
    assert!(
        container_mounting_claim(&p, "app-data").is_none(),
        "two mounters: no basis to prefer either"
    );
}
