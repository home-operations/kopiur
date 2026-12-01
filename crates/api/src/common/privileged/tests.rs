use super::*;
use crate::common::{ResolvedMover, resolve_mover};

fn root_sc() -> SecurityContext {
    SecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(false),
        ..Default::default()
    }
}

fn resolved(
    sc: Option<&SecurityContext>,
    privileged: Option<bool>,
    op: MoverOperation,
) -> ResolvedMover {
    resolve_mover(None, sc, None, None, None, None).with_privileged_mode(privileged, op)
}

fn adds(m: &ResolvedMover) -> Vec<String> {
    m.security_context
        .capabilities
        .as_ref()
        .and_then(|c| c.add.clone())
        .unwrap_or_default()
}

fn drops(m: &ResolvedMover) -> Vec<String> {
    m.security_context
        .capabilities
        .as_ref()
        .and_then(|c| c.drop.clone())
        .unwrap_or_default()
}

/// #552: the reported configuration. A privileged root backup must be able to read a
/// 0660 file owned by someone else, which takes DAC_OVERRIDE — while still dropping
/// every other capability.
#[test]
fn privileged_root_backup_gets_dac_override_and_still_drops_all() {
    let m = resolved(Some(&root_sc()), Some(true), MoverOperation::Backup);
    assert_eq!(adds(&m), vec!["DAC_OVERRIDE"]);
    assert_eq!(drops(&m), vec!["ALL"]);
    assert_eq!(m.security_context.run_as_user, Some(0));
    assert_eq!(m.security_context.run_as_non_root, Some(false));
    assert_eq!(m.security_context.allow_privilege_escalation, Some(false));
}

#[test]
fn privileged_root_restore_gets_the_four_ownership_capabilities() {
    let m = resolved(Some(&root_sc()), Some(true), MoverOperation::Restore);
    assert_eq!(adds(&m), vec!["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID"]);
    assert_eq!(drops(&m), vec!["ALL"]);
}

/// Root alone stays capability-less: privilege is an explicit opt-in.
#[test]
fn non_privileged_root_gets_no_capabilities() {
    for op in [MoverOperation::Backup, MoverOperation::Restore] {
        for pm in [None, Some(false)] {
            let m = resolved(Some(&root_sc()), pm, op);
            assert!(adds(&m).is_empty(), "{op:?} {pm:?}");
            assert_eq!(drops(&m), vec!["ALL"]);
        }
    }
}

#[test]
fn user_added_capabilities_are_kept_and_unioned() {
    let mut sc = root_sc();
    sc.capabilities = Some(Capabilities {
        add: Some(vec!["SETUID".into(), "cap_dac_override".into()]),
        drop: None,
    });
    let m = resolved(Some(&sc), Some(true), MoverOperation::Restore);
    assert_eq!(
        adds(&m),
        vec!["SETUID", "cap_dac_override", "CHOWN", "FOWNER", "FSETID"],
        "nothing the user asked for is removed and DAC_OVERRIDE is not duplicated"
    );
    assert_eq!(
        drops(&m),
        vec!["ALL"],
        "the hardened drop:[ALL] survives an add-only override"
    );
}

/// No layer pins a UID: privilegedMode never picks one (it never changes who writes
/// repository blobs), so the mover keeps the image's non-root user and is granted
/// nothing — and the user is told.
#[test]
fn privileged_with_no_pinned_uid_keeps_the_uid_grants_nothing_and_warns() {
    for op in [MoverOperation::Backup, MoverOperation::Restore] {
        let base = resolve_mover(None, None, None, None, None, None);
        let (m, effect) = base.clone().with_privileged_mode_effect(Some(true), op);
        assert_eq!(m, base, "{op:?}: uid/runAsNonRoot/caps unchanged");
        assert_eq!(m.security_context.run_as_user, None);
        assert_eq!(m.security_context.run_as_non_root, Some(true));
        assert!(adds(&m).is_empty());
        assert_eq!(effect, PrivilegedModeEffect::InertUnsetUid);
        let msg = effect.warning().expect("inert privilegedMode warns");
        assert!(
            msg.contains("root mover") && msg.contains("Fix: set securityContext.runAsUser: 0"),
            "{msg}"
        );
    }
}

/// A pinned non-zero UID is respected, and nothing inert is added.
#[test]
fn privileged_with_a_pinned_non_root_uid_grants_nothing_and_warns() {
    let sc = SecurityContext {
        run_as_user: Some(1000),
        ..Default::default()
    };
    let base = resolve_mover(None, Some(&sc), None, None, None, None);
    let (out, _, effect) = apply_privileged_mode(
        base.security_context.clone(),
        base.pod_security_context.clone(),
        Some(true),
        MoverOperation::Backup,
    );
    assert_eq!(out, base.security_context);
    assert_eq!(effect, PrivilegedModeEffect::InertNonRootUid { uid: 1000 });
    let msg = effect.warning().expect("inert privilegedMode warns");
    assert!(msg.contains("UID 1000") && msg.contains("Fix:"), "{msg}");
}

/// A pod-level root UID is root too (kubelet precedence).
#[test]
fn pod_level_root_is_granted() {
    let psc = PodSecurityContext {
        run_as_user: Some(0),
        ..Default::default()
    };
    let m = resolve_mover(None, None, Some(&psc), None, None, None)
        .with_privileged_mode(Some(true), MoverOperation::Backup);
    assert_eq!(adds(&m), vec!["DAC_OVERRIDE"]);
    assert_eq!(m.security_context.run_as_user, Some(0));
}

#[test]
fn repository_only_operations_grant_nothing() {
    for op in [
        MoverOperation::Maintenance,
        MoverOperation::Verify,
        MoverOperation::Bootstrap,
        MoverOperation::RepositoryReplicate,
        MoverOperation::SnapshotReplicate,
        MoverOperation::SnapshotDelete,
        MoverOperation::SnapshotPin,
        MoverOperation::Browse,
    ] {
        let base = resolve_mover(None, Some(&root_sc()), None, None, None, None);
        let m = base.clone().with_privileged_mode(Some(true), op);
        assert_eq!(m, base, "{op:?}");
    }
}

#[test]
fn admission_warning_unless_the_spec_pins_root() {
    use crate::common::MoverSpec;
    let non_root = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        privileged_mode: Some(true),
        ..Default::default()
    };
    assert!(
        non_root
            .privileged_mode_warning(MoverOperation::Backup)
            .is_some()
    );
    // Not for an operation privilegedMode grants nothing to anyway.
    assert!(
        non_root
            .privileged_mode_warning(MoverOperation::Maintenance)
            .is_none()
    );
    let root = MoverSpec {
        security_context: Some(root_sc()),
        privileged_mode: Some(true),
        ..Default::default()
    };
    assert!(
        root.privileged_mode_warning(MoverOperation::Restore)
            .is_none()
    );
    let unset = MoverSpec {
        privileged_mode: Some(true),
        ..Default::default()
    };
    // No uid on the object itself: the repository's moverDefaults may still pin
    // root, which admission cannot see, so it stays silent rather than warn on a
    // config that may be correct. The controller's PrivilegedModeInert Event,
    // which sees the merged context, reports the truly-inert case.
    assert!(
        unset
            .privileged_mode_warning(MoverOperation::Backup)
            .is_none(),
        "admission must not guess about a uid moverDefaults may pin"
    );
    let off = MoverSpec {
        privileged_mode: Some(false),
        ..non_root.clone()
    };
    assert!(
        off.privileged_mode_warning(MoverOperation::Backup)
            .is_none()
    );
}

#[test]
fn apply_is_idempotent() {
    for op in [MoverOperation::Backup, MoverOperation::Restore] {
        let once = resolved(Some(&root_sc()), Some(true), op);
        let twice = once.clone().with_privileged_mode(Some(true), op);
        assert_eq!(once, twice, "{op:?}");
    }
}

/// Every granted capability is on the PSS baseline allow list.
#[test]
fn every_grant_is_pss_baseline() {
    const BASELINE: &[&str] = &[
        "AUDIT_WRITE",
        "CHOWN",
        "DAC_OVERRIDE",
        "FOWNER",
        "FSETID",
        "KILL",
        "MKNOD",
        "NET_BIND_SERVICE",
        "SETFCAP",
        "SETGID",
        "SETPCAP",
        "SETUID",
        "SYS_CHROOT",
    ];
    for op in [MoverOperation::Backup, MoverOperation::Restore] {
        for cap in op.privileged_capabilities() {
            assert!(BASELINE.contains(cap), "{cap} is not PSS baseline");
        }
    }
}

#[test]
fn read_bypass_detection() {
    let mut sc = root_sc();
    assert!(!bypasses_read_permission_checks(&sc));
    for cap in ["DAC_OVERRIDE", "CAP_DAC_READ_SEARCH", "dac_override"] {
        sc.capabilities = Some(Capabilities {
            add: Some(vec![cap.into()]),
            drop: Some(vec!["ALL".into()]),
        });
        assert!(bypasses_read_permission_checks(&sc), "{cap}");
    }
    sc.capabilities = Some(Capabilities {
        add: Some(vec!["CHOWN".into()]),
        drop: None,
    });
    assert!(!bypasses_read_permission_checks(&sc));
    let privileged = SecurityContext {
        privileged: Some(true),
        ..Default::default()
    };
    assert!(bypasses_read_permission_checks(&privileged));
}
