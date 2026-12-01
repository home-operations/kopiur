use super::*;
use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

#[test]
fn webhook_stays_silent_unless_run_as_user_is_pinned() {
    // No mover → silent.
    assert!(pinned_mover_identity(None).is_none());

    // Mover with only a pod fsGroup (no pinned UID) → silent (UID is image-determined,
    // and the webhook lacks moverDefaults to resolve it).
    let unpinned = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_non_root: Some(true),
            ..Default::default()
        }),
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(2000),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(pinned_mover_identity(Some(&unpinned)).is_none());

    // Mover with an explicit runAsUser → assessable.
    let pinned = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(65532),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        pinned_mover_identity(Some(&pinned)).and_then(|i| i.uid),
        Some(65532)
    );
}

/// #254: the mover ALWAYS gets `fsGroup: 65532` from the hardened base, so a recipe
/// that pins only `runAsUser` still has one — the raw spec just cannot see it. Reading
/// the raw spec made admission warn `LikelyIncompatible` for the very configuration
/// `readOnly: false` exists to enable, while the controller (which resolves properly)
/// said `FsGroupMayApply`.
#[test]
fn the_admission_identity_carries_the_hardened_default_fs_group() {
    let uid_only = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let id = pinned_mover_identity(Some(&uid_only)).expect("a pinned UID yields an identity");
    assert_eq!(id.uid, Some(1000));
    assert_eq!(
        id.fs_group,
        Some(65532),
        "the resolved mover runs with the hardened fsGroup even though the recipe \
             never mentions one — the raw spec reports None and contradicts the controller"
    );
    assert!(
        id.groups.contains(&65532),
        "and it lands in the process group set too"
    );
}

/// #552: admission judges the same `privilegedMode` grant the controller applies. A
/// privileged root reads everything (root + DAC_OVERRIDE); plain root does not, and
/// `privilegedMode` alone never picks a UID (it stays unpinned, so nothing to judge).
#[test]
fn the_admission_identity_applies_privileged_mode() {
    let root = SecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(false),
        ..Default::default()
    };
    let privileged_root = MoverSpec {
        security_context: Some(root.clone()),
        privileged_mode: Some(true),
        ..Default::default()
    };
    assert!(
        pinned_mover_identity(Some(&privileged_root))
            .expect("pinned")
            .reads_any_file
    );
    let plain_root = MoverSpec {
        security_context: Some(root),
        ..Default::default()
    };
    assert!(
        !pinned_mover_identity(Some(&plain_root))
            .expect("pinned")
            .reads_any_file
    );
    let implied = MoverSpec {
        privileged_mode: Some(true),
        ..Default::default()
    };
    assert!(
        pinned_mover_identity(Some(&implied)).is_none(),
        "privilegedMode alone pins no uid"
    );
}

/// The resolve must NOT start warning about every default policy: the hardened base
/// sets `runAsNonRoot` but pins no `runAsUser`, so an unpinned recipe still resolves to
/// no UID and stays silent.
#[test]
fn resolving_does_not_invent_a_uid_for_an_unpinned_recipe() {
    assert!(pinned_mover_identity(Some(&MoverSpec::default())).is_none());
    let psc_only = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            fs_group: Some(2000),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(
        pinned_mover_identity(Some(&psc_only)).is_none(),
        "an fsGroup alone must not make the mover's UID knowable"
    );
}

/// #464 documented behaviour change. A `Snapshot`'s `spec.mover` is merged OVER the
/// policy's before the warning is computed, so the judged identity is the RUN's, not
/// the recipe's. Two consequences worth pinning:
///
/// 1. A snapshot-level `runAsUser` replaces the policy's — the warning is about the
///    UID that will actually read the source.
/// 2. A snapshot that ADDS an `inheritSecurityContextFrom` on top of a policy that
///    pinned a UID now SILENCES the warning the policy alone used to emit. That is
///    correct, not a regression: every inherit mode resolves against a live workload
///    (or a recorded identity) at reconcile time, and judging it from the explicit
///    context alone would warn about a mismatch the operator will not produce. The
///    reconcile-time condition remains the authoritative check.
#[test]
fn a_snapshot_level_mover_decides_the_admission_warning_identity() {
    use api::common::{InheritSecurityContextFrom, PvcConsumerInherit};

    let policy_mover = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };

    // (1) The snapshot's UID wins.
    let override_uid = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(2000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let merged = override_uid.merge_over(Some(&policy_mover));
    assert_eq!(
        pinned_mover_identity(Some(&merged)).and_then(|i| i.uid),
        Some(2000)
    );
    // …and the policy alone would have been judged as 1000, so the merge is what
    // moved the verdict.
    assert_eq!(
        pinned_mover_identity(Some(&policy_mover)).and_then(|i| i.uid),
        Some(1000)
    );

    // (2) Adding an inherit silences the warning the policy alone emitted.
    let adds_inherit = MoverSpec {
        inherit_security_context_from: Some(InheritSecurityContextFrom::PvcConsumer(
            PvcConsumerInherit::default(),
        )),
        ..Default::default()
    };
    let merged = adds_inherit.merge_over(Some(&policy_mover));
    assert_eq!(
        merged.security_context.as_ref().and_then(|s| s.run_as_user),
        Some(1000),
        "the policy's UID still falls through as the inherit FALLBACK"
    );
    assert!(
        pinned_mover_identity(Some(&merged)).is_none(),
        "an inherit on the merged mover makes the real identity reconcile-time-only, \
             so admission must stay silent"
    );
}
