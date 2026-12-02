use super::*;

#[test]
fn inherit_picks_named_container_else_first() {
    // Named container wins.
    let pod = pod_with(
        Some("Running"),
        &[("sidecar", Some(101)), ("app", Some(1000))],
        None,
    );
    let pods = std::slice::from_ref(&pod);
    let (csc, _) = inherited_security_context_from_pods(pods, Some("app"), "ns", "app=x")
        .unwrap()
        .contexts;
    assert_eq!(csc.unwrap().run_as_user, Some(1000));
    // No container named → the pod's FIRST container.
    let (csc, _) = inherited_security_context_from_pods(pods, None, "ns", "app=x")
        .unwrap()
        .contexts;
    assert_eq!(csc.unwrap().run_as_user, Some(101));
}

#[test]
fn inherit_copies_both_container_and_pod_security_context() {
    // The workload's CONTAINER runAsUser AND its POD fsGroup are both inherited, so an
    // inheriting mover matches the app at both levels (UID + writable-volume fsGroup).
    let pod = pod_with(Some("Running"), &[("app", Some(1000))], Some(1000));
    let (csc, psc) = inherited_security_context_from_pods(&[pod], Some("app"), "ns", "app=x")
        .unwrap()
        .contexts;
    assert_eq!(csc.unwrap().run_as_user, Some(1000));
    assert_eq!(psc.unwrap().fs_group, Some(1000));

    // A workload with ONLY a pod-level context (no container securityContext) still
    // inherits successfully — the pod context alone is enough.
    let pod = pod_with(Some("Running"), &[("app", None)], Some(2000));
    let (csc, psc) = inherited_security_context_from_pods(&[pod], Some("app"), "ns", "app=x")
        .unwrap()
        .contexts;
    assert!(csc.is_none());
    assert_eq!(psc.unwrap().fs_group, Some(2000));
}

#[test]
fn inherit_reports_the_pod_and_container_it_read() {
    // Provenance is load-bearing: the reconciler reports the mover's identity from WHERE the
    // context came from. Asserting a match from "the inherit branch ran" is the bug this
    // field exists to prevent, so the source must be nameable.
    let mut pod = pod_with(
        Some("Running"),
        &[("sidecar", Some(101)), ("app", Some(1000))],
        None,
    );
    pod.metadata.name = Some("app-7c9d8f5b6-h2k4p".to_string());
    let src = inherited_security_context_from_pods(&[pod], Some("app"), "ns", "app=x").unwrap();
    assert_eq!(src.pod, "app-7c9d8f5b6-h2k4p");
    assert_eq!(src.container.as_deref(), Some("app"));
    assert_eq!(src.uid(), Some(1000));
}

#[test]
fn inherit_from_a_uidless_workload_pins_no_uid() {
    // THE REPORTED BUG. A workload whose securityContext block exists but pins no runAsUser
    // (its UID comes from the image's USER line) inherits "successfully" — the block is
    // non-empty, so the extractor is happy — yet contributes NO uid. The mover then silently
    // runs as its own image's 65532 and fails to read the source with permission denied.
    //
    // This is why `SecurityContextCompatible` may never be asserted from the fact that the
    // pvcConsumer branch ran: here it would claim a UID match "by construction" that does not
    // exist. `uid() == None` is the signal the honest assessment keys on.
    let mut pod = pod_with(Some("Running"), &[("app", None)], Some(65532));
    // A hardened-but-UID-less container context — the bjw-s / restricted-PSA house style.
    pod.spec.as_mut().unwrap().containers[0].security_context =
        Some(k8s_openapi::api::core::v1::SecurityContext {
            allow_privilege_escalation: Some(false),
            ..Default::default()
        });
    let src = inherited_security_context_from_pods(&[pod], Some("app"), "ns", "app=x").unwrap();
    assert!(
        src.contexts.0.is_some(),
        "the container block exists, so the extractor accepts it — that is the trap"
    );
    assert_eq!(
        src.uid(),
        None,
        "inheriting pinned no UID: the mover would run as its own image's 65532"
    );
}

#[test]
fn inherit_uid_follows_kubelet_precedence() {
    // container.runAsUser wins over pod.runAsUser; pod-level is the fallback. Shared with
    // the invariants + compat engines via `effective_run_as_user`, so they cannot fork.
    let mut pod = pod_with(Some("Running"), &[("app", Some(1000))], None);
    pod.spec.as_mut().unwrap().security_context =
        Some(k8s_openapi::api::core::v1::PodSecurityContext {
            run_as_user: Some(2000),
            ..Default::default()
        });
    let src = inherited_security_context_from_pods(&[pod], Some("app"), "ns", "app=x").unwrap();
    assert_eq!(src.uid(), Some(1000), "container-level runAsUser wins");

    // Pod-level only (the very common chart shape) still pins the UID.
    let mut pod = pod_with(Some("Running"), &[("app", None)], None);
    pod.spec.as_mut().unwrap().security_context =
        Some(k8s_openapi::api::core::v1::PodSecurityContext {
            run_as_user: Some(568),
            ..Default::default()
        });
    let src = inherited_security_context_from_pods(&[pod], Some("app"), "ns", "app=x").unwrap();
    assert_eq!(src.uid(), Some(568), "pod-level runAsUser is the fallback");
}

// --- `inherited ⊂ explicit`: the recipe's explicit context is the HIGHER layer. ---
//
// These exercise the same merge helpers `resolve_mover_security_contexts` calls, without a
// kube::Client. The end-to-end ladder (`hardened ⊂ moverDefaults ⊂ inherited ⊂ explicit`) is
// covered in `kopiur-api`'s `resolve_mover` tests.

/// What the resolver does once a workload's contexts are in hand.
#[cfg(test)]
fn merge_explicit_over_inherited(
    inherited: (
        Option<k8s_openapi::api::core::v1::SecurityContext>,
        Option<k8s_openapi::api::core::v1::PodSecurityContext>,
    ),
    explicit: &kopiur_api::common::MoverSpec,
) -> (
    Option<k8s_openapi::api::core::v1::SecurityContext>,
    Option<k8s_openapi::api::core::v1::PodSecurityContext>,
) {
    kopiur_api::common::merge_context_pair(
        inherited.0.as_ref(),
        inherited.1.as_ref(),
        explicit.security_context.as_ref(),
        explicit.pod_security_context.as_ref(),
    )
}

#[test]
fn explicit_pod_level_uid_displaces_an_inherited_container_level_uid() {
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

    // Cross-dimension precedence at the fold itself: the workload pins uid 1000 at the
    // container level, the recipe pins uid 2000 at the POD level. Explicit is the higher
    // layer, so the effective identity must be 2000 — the pair merge promotes it into the
    // container context so the inherited container value cannot shadow it.
    let inherited = (
        Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        None,
    );
    let explicit = kopiur_api::common::MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            run_as_user: Some(2000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (sc, psc) = merge_explicit_over_inherited(inherited, &explicit);
    assert_eq!(
        kopiur_api::common::effective_run_as_user(sc.as_ref(), psc.as_ref()),
        Some(2000),
        "the explicit pod-level uid is the higher layer and must win"
    );
}

#[test]
fn explicit_security_context_overrides_the_inherited_one() {
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

    // Workload pins uid 1000 + fsGroup 1000; the recipe forces uid 2000 and says nothing
    // about groups. What you WROTE wins; what you left blank is inherited.
    let inherited = (
        Some(SecurityContext {
            run_as_user: Some(1000),
            run_as_group: Some(1000),
            ..Default::default()
        }),
        Some(PodSecurityContext {
            fs_group: Some(1000),
            ..Default::default()
        }),
    );
    let explicit = kopiur_api::common::MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(2000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (sc, psc) = merge_explicit_over_inherited(inherited, &explicit);
    assert_eq!(
        sc.as_ref().unwrap().run_as_user,
        Some(2000),
        "the explicit runAsUser must win — it is the higher layer"
    );
    assert_eq!(
        sc.unwrap().run_as_group,
        Some(1000),
        "runAsGroup was not written, so the inherited value fills it"
    );
    assert_eq!(
        psc.unwrap().fs_group,
        Some(1000),
        "the pod context is inherited wholesale when the recipe is silent"
    );
}

#[test]
fn inherited_values_fill_what_the_recipe_leaves_blank() {
    use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

    // The mirror image: the recipe pins only an fsGroup (e.g. to make a cache writable) and
    // inherits the identity. Neither layer is all-or-nothing.
    let inherited = (
        Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        Some(PodSecurityContext {
            fs_group: Some(1000),
            supplemental_groups: Some(vec![3001]),
            ..Default::default()
        }),
    );
    let explicit = kopiur_api::common::MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(2500),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (sc, psc) = merge_explicit_over_inherited(inherited, &explicit);
    assert_eq!(
        sc.unwrap().run_as_user,
        Some(1000),
        "the inherited UID survives — the recipe never mentioned it"
    );
    let psc = psc.unwrap();
    assert_eq!(psc.fs_group, Some(2500), "the explicit fsGroup wins");
    assert_eq!(
        psc.supplemental_groups,
        Some(vec![3001]),
        "an unmentioned pod field keeps its inherited value (NFS shared-group recipe)"
    );
}

#[test]
fn explicit_context_stands_alone_when_nothing_was_inherited() {
    use k8s_openapi::api::core::v1::SecurityContext;

    // The fallback shape: inheritance yielded nothing, so the recipe's context is all there is.
    let explicit = kopiur_api::common::MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (sc, psc) = merge_explicit_over_inherited((None, None), &explicit);
    assert_eq!(sc.unwrap().run_as_user, Some(1000));
    assert!(psc.is_none());
}

#[test]
fn inherit_prefers_a_running_pod() {
    // A Pending replica (uid 5) and a Running one (uid 1000) match — Running wins.
    let pending = pod_with(Some("Pending"), &[("app", Some(5))], None);
    let running = pod_with(Some("Running"), &[("app", Some(1000))], None);
    let (csc, _) =
        inherited_security_context_from_pods(&[pending, running], Some("app"), "ns", "app=x")
            .unwrap()
            .contexts;
    assert_eq!(csc.unwrap().run_as_user, Some(1000));
}

#[test]
fn inherit_errors_are_actionable() {
    // Each message must carry WHAT went wrong, WHERE (so it can be found), and a FIX the user
    // can act on — a bare "no pod matches" leaves someone staring at a held Snapshot.

    // No pod matches.
    let err =
        inherited_security_context_from_pods(&[], Some("app"), "billing", "app=x").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("no pod matches"), "what: {msg}");
    assert!(
        msg.contains("billing") && msg.contains("app=x"),
        "where — the namespace and the selector that found nothing: {msg}"
    );
    assert!(
        msg.contains("Scale it up") && msg.contains("podSelector.matchLabels"),
        "fix — the two things that actually resolve it: {msg}"
    );
    assert!(
        msg.contains("mover.securityContext.runAsUser") && msg.contains("fallback"),
        "fix — and the fallback, which is the difference between a held run and a running \
         one, so the message must not merely offer it as an 'alternative': {msg}"
    );

    // Named container absent.
    let pod = pod_with(Some("Running"), &[("app", Some(1000))], None);
    let err =
        inherited_security_context_from_pods(&[pod], Some("nope"), "billing", "app=x").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("no container `nope`"), "what + where: {msg}");
    assert!(
        msg.contains("inheritSecurityContextFrom.container"),
        "fix — name the field to correct: {msg}"
    );

    // The pod has NEITHER a container nor a pod-level securityContext to inherit.
    let bare = pod_with(Some("Running"), &[("app", None)], None);
    let err =
        inherited_security_context_from_pods(&[bare], Some("app"), "billing", "app=x").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("sets no securityContext"), "what: {msg}");
    assert!(
        msg.contains("comes from its container image"),
        "why — the non-obvious part users hit, and the reason inheriting cannot help: {msg}"
    );
    assert!(
        msg.contains("Set runAsUser on the workload")
            && msg.contains("mover.securityContext.runAsUser"),
        "fix — both remedies: {msg}"
    );
}

#[test]
fn pvc_consumer_error_names_the_claim_and_the_fallback() {
    // The `pvcConsumer` twin of the above: the message must name the claim it looked for (so
    // the user knows WHICH PVC has no consumer) and the fallback that keeps backups running.
    let err = pvc_consumer_security_context_from_pods(&[], "pgdata", "db", None).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("`pgdata`") && msg.contains("`db`"),
        "where — the claim and namespace: {msg}"
    );
    assert!(
        msg.contains("Scale the workload up"),
        "fix — the primary remedy: {msg}"
    );
    assert!(
        msg.contains("mover.securityContext.runAsUser") && msg.contains("fallback"),
        "fix — the fallback that avoids the hold entirely: {msg}"
    );
}

// --- workloadSelector pick (CTL-A-16): deterministic and self-excluding -----

fn named(mut pod: k8s_openapi::api::core::v1::Pod, name: &str) -> k8s_openapi::api::core::v1::Pod {
    pod.metadata.name = Some(name.into());
    pod.metadata.namespace = Some("ns".into());
    pod
}

#[test]
fn inherited_security_context_prefers_sorted_running_pod() {
    // Two Running replicas with different UIDs: the pick must not depend on the
    // apiserver's list order, or the mover's UID flips between reconciles.
    let a = named(
        pod_with(Some("Running"), &[("app", Some(1000))], None),
        "app-a",
    );
    let b = named(
        pod_with(Some("Running"), &[("app", Some(2000))], None),
        "app-b",
    );
    for pods in [[a.clone(), b.clone()], [b, a]] {
        let src = inherited_security_context_from_pods(&pods, Some("app"), "ns", "app=x").unwrap();
        assert_eq!(src.pod, "app-a", "lexicographically first Running pod");
        assert_eq!(src.contexts.0.unwrap().run_as_user, Some(1000));
    }
}

#[test]
fn inherited_security_context_skips_kopiur_managed_pod() {
    let mut mover = named(
        pod_with(Some("Running"), &[("app", Some(0))], None),
        "a-mover",
    );
    mover.metadata.labels = Some(std::collections::BTreeMap::from([(
        "app.kubernetes.io/managed-by".to_string(),
        "kopiur".to_string(),
    )]));
    let workload = named(
        pod_with(Some("Running"), &[("app", Some(1000))], None),
        "z-app",
    );
    let src = inherited_security_context_from_pods(
        &[mover.clone(), workload],
        Some("app"),
        "ns",
        "app=x",
    )
    .unwrap();
    assert_eq!(src.pod, "z-app", "a kopiur pod is never inherited from");
    // A selector matching ONLY kopiur pods reports the no-match dependency.
    let err = inherited_security_context_from_pods(&[mover], Some("app"), "ns", "app=x")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("no pod matches mover.inheritSecurityContextFrom"),
        "{err}"
    );
}
