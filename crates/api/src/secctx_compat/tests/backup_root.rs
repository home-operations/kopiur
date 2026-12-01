use super::*;

/// A root mover that can bypass permission checks (here: `privilegedMode`'s
/// `DAC_OVERRIDE`) reads everything, independent of any workload.
#[test]
fn root_mover_with_dac_override_is_compatible_even_with_no_consumer() {
    for caps in [&["DAC_OVERRIDE"][..], &["CAP_DAC_READ_SEARCH"][..]] {
        let m = mover_identity(&root_with(caps), None);
        assert!(m.reads_any_file, "{caps:?}");
        assert!(matches!(
            assess_read_compat(&m, &[], true),
            MoverReadCompat::Compatible {
                basis: CompatBasis::RootMover
            }
        ));
    }
}

/// #552: root with `drop: [ALL]` and nothing added holds no `DAC_OVERRIDE`, so the
/// kernel applies normal permission checks to it. It must NOT be reported as
/// "reads everything" — it falls through to the ordinary uid/gid assessment.
#[test]
fn root_mover_without_capabilities_is_not_root_compatible() {
    let m = mover_identity(&root_with(&[]), None);
    assert!(!m.reads_any_file);
    assert!(matches!(
        assess_read_compat(&m, &[], true),
        MoverReadCompat::Unknown {
            why: UnknownReason::NoConsumerPod
        }
    ));
    // A workload writing as root: uid 0 matches every writer, so ownership reads.
    let w = workload_identity(&pod("app-0", "ns", Some(0), None, "data"));
    assert!(matches!(
        assess_read_compat(&m, std::slice::from_ref(&w), true),
        MoverReadCompat::Compatible {
            basis: CompatBasis::ExactUidMatch
        }
    ));
    // A workload writing as 1000 with no shared group: near-certain unreadable.
    let w = workload_identity(&pod("app-0", "ns", Some(1000), None, "data"));
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::LikelyIncompatible { mover_uid: 0, .. }
    ));
}

/// The full #552 path: `privilegedMode` on a root backup mover yields a `RootMover`
/// verdict; the same root mover without it does not.
#[test]
fn privileged_mode_is_what_makes_a_root_backup_read_everything() {
    let root = sc(Some(0), None, Some(false));
    for (pm, expect_root) in [(Some(true), true), (None, false)] {
        let resolved = crate::common::resolve_mover(None, Some(&root), None, None, None, None)
            .with_privileged_mode(pm, crate::common::MoverOperation::Backup);
        let m = mover_identity(
            &resolved.security_context,
            resolved.pod_security_context.as_ref(),
        );
        assert_eq!(
            matches!(
                assess_read_compat(&m, &[], true),
                MoverReadCompat::Compatible {
                    basis: CompatBasis::RootMover
                }
            ),
            expect_root,
            "{pm:?}"
        );
    }
}

#[test]
fn pod_level_root_mover_is_root() {
    // Container UID unset, pod UID 0 → effective root (the precedence bug guard).
    // `privileged: true` is what lets that root bypass permission checks.
    let m = mover_identity(
        &SecurityContext {
            privileged: Some(true),
            ..Default::default()
        },
        Some(&psc(Some(0), None, vec![])),
    );
    assert_eq!(m.uid, Some(0));
    assert!(matches!(
        assess_read_compat(&m, &[], true),
        MoverReadCompat::Compatible {
            basis: CompatBasis::RootMover
        }
    ));
}
