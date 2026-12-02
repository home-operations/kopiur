use super::*;
use k8s_openapi::api::core::v1::Capabilities;

/// Helper: a container SC with the hardened-relevant fields set.
fn sc(run_as_user: Option<i64>, run_as_non_root: Option<bool>) -> SecurityContext {
    SecurityContext {
        run_as_user,
        run_as_non_root,
        ..Default::default()
    }
}

// --- INV-1 ---

#[test]
fn inv1_container_root_uid_clears_run_as_non_root() {
    let (out, _) = enforce_security_context_invariants(sc(Some(0), Some(true)), None);
    assert_eq!(out.run_as_user, Some(0));
    assert_eq!(out.run_as_non_root, Some(false));
}

#[test]
fn inv1_pod_root_uid_clears_container_run_as_non_root() {
    // Effective UID = container.runAsUser ?? pod.runAsUser → the pod's 0 wins.
    let psc = PodSecurityContext {
        run_as_user: Some(0),
        ..Default::default()
    };
    let (out_sc, out_psc) = enforce_security_context_invariants(sc(None, Some(true)), Some(psc));
    assert_eq!(
        out_sc.run_as_non_root,
        Some(false),
        "pod-level root UID clears the container's runAsNonRoot:true"
    );
    // The pod context had no runAsNonRoot to clear — left as-is, never Some(true).
    assert_ne!(out_psc.unwrap().run_as_non_root, Some(true));
}

#[test]
fn inv1_pod_level_run_as_non_root_true_with_pod_root_uid_is_cleared() {
    let psc = PodSecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(true),
        ..Default::default()
    };
    let (_, out_psc) = enforce_security_context_invariants(SecurityContext::default(), Some(psc));
    assert_eq!(out_psc.unwrap().run_as_non_root, Some(false));
}

#[test]
fn inv1_nonroot_uid_is_untouched() {
    let (out, _) = enforce_security_context_invariants(sc(Some(2000), Some(true)), None);
    assert_eq!(
        out.run_as_non_root,
        Some(true),
        "non-root UID keeps the hardening"
    );
}

#[test]
fn inv1_unset_run_as_non_root_with_root_uid_stays_unset() {
    // Nothing to fix: runAsUser:0 with runAsNonRoot unset is already kubelet-valid.
    let (out, _) = enforce_security_context_invariants(sc(Some(0), None), None);
    assert_eq!(out.run_as_non_root, None);
}

// --- INV-2 ---

#[test]
fn inv2_privileged_clears_no_privilege_escalation() {
    let input = SecurityContext {
        privileged: Some(true),
        allow_privilege_escalation: Some(false),
        ..Default::default()
    };
    let (out, _) = enforce_security_context_invariants(input, None);
    assert_eq!(
        out.allow_privilege_escalation,
        Some(true),
        "privileged:true is incompatible with allowPrivilegeEscalation:false"
    );
}

#[test]
fn inv2_cap_sys_admin_clears_no_privilege_escalation() {
    let input = SecurityContext {
        allow_privilege_escalation: Some(false),
        capabilities: Some(Capabilities {
            add: Some(vec!["CAP_SYS_ADMIN".to_string()]),
            drop: Some(vec!["ALL".to_string()]),
        }),
        ..Default::default()
    };
    let (out, _) = enforce_security_context_invariants(input, None);
    assert_eq!(out.allow_privilege_escalation, Some(true));
    // Unrelated capabilities are untouched.
    assert_eq!(out.capabilities.unwrap().drop.unwrap(), vec!["ALL"]);
}

#[test]
fn inv2_unprivileged_keeps_hardened_no_escalation() {
    // The common case: no privilege requested → the hardened allowPrivilegeEscalation:false
    // must survive (we must never relax hardening for a normal mover).
    let input = SecurityContext {
        allow_privilege_escalation: Some(false),
        capabilities: Some(Capabilities {
            add: Some(vec!["NET_BIND_SERVICE".to_string()]),
            drop: Some(vec!["ALL".to_string()]),
        }),
        ..Default::default()
    };
    let (out, _) = enforce_security_context_invariants(input, None);
    assert_eq!(out.allow_privilege_escalation, Some(false));
}

// --- composition / general properties ---

#[test]
fn combined_root_and_privileged_fixes_both() {
    let input = SecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(true),
        privileged: Some(true),
        allow_privilege_escalation: Some(false),
        ..Default::default()
    };
    let (out, _) = enforce_security_context_invariants(input, None);
    assert_eq!(out.run_as_non_root, Some(false));
    assert_eq!(out.allow_privilege_escalation, Some(true));
}

#[test]
fn a_fully_hardened_nonroot_context_is_unchanged() {
    // The default mover: runAsNonRoot:true, ape:false, no root UID, no privilege →
    // every invariant is a no-op.
    let input = crate::common::hardened_security_context();
    let (out, _) = enforce_security_context_invariants(input.clone(), None);
    assert_eq!(
        out, input,
        "invariants must not touch an already-valid hardened context"
    );
}

#[test]
fn all_invariants_are_idempotent() {
    // Applying the full set twice equals applying it once — a property every invariant
    // must preserve so repeated reconciles never oscillate.
    let cases = [
        (sc(Some(0), Some(true)), None),
        (
            SecurityContext {
                privileged: Some(true),
                allow_privilege_escalation: Some(false),
                ..Default::default()
            },
            None,
        ),
        (
            sc(None, Some(true)),
            Some(PodSecurityContext {
                run_as_user: Some(0),
                run_as_non_root: Some(true),
                ..Default::default()
            }),
        ),
    ];
    for (sc_in, psc_in) in cases {
        let once = enforce_security_context_invariants(sc_in.clone(), psc_in.clone());
        let twice = enforce_security_context_invariants(once.0.clone(), once.1.clone());
        assert_eq!(once, twice, "invariants must be idempotent");
    }
}
