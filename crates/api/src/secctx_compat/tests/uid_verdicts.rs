use super::*;

#[test]
fn stock_hardened_mover_is_unknown_never_warns() {
    // Hardened mover: runAsNonRoot:true, no runAsUser → UID unpinned → Unknown.
    let resolved = crate::common::resolve_mover(None, None, None, None, None, None);
    let m = mover_identity(
        &resolved.security_context,
        resolved.pod_security_context.as_ref(),
    );
    let w = workload_identity(&pod("pg-0", "db", Some(999), None, "data"));
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::Unknown {
            why: UnknownReason::MoverUidUnpinned
        }
    ));
}

#[test]
fn exact_uid_match_is_compatible() {
    let m = mover_identity(&sc(Some(999), None, Some(true)), None);
    let w = workload_identity(&pod("pg-0", "db", Some(999), None, "data"));
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::Compatible {
            basis: CompatBasis::ExactUidMatch
        }
    ));
}

#[test]
fn disjoint_uid_no_group_is_likely_incompatible() {
    let m = mover_identity(&sc(Some(65532), None, Some(true)), None);
    let w = workload_identity(&pod("pg-0", "db", Some(999), None, "data"));
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::LikelyIncompatible { .. }
    ));
}

#[test]
fn group_overlap_softens_to_unknown() {
    // Mover non-root 65532 with supplementalGroup 2000; workload writes as 999 with
    // fsGroup 2000 → shared group 2000 → abstain (might group-read).
    let m = mover_identity(
        &sc(Some(65532), None, Some(true)),
        Some(&psc(None, None, vec![2000])),
    );
    let w = workload_identity(&pod("pg-0", "db", Some(999), Some(2000), "data"));
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::Unknown {
            why: UnknownReason::OnlyGroupOverlap
        }
    ));
}

#[test]
fn root_init_container_writer_is_unknown_not_compatible() {
    // Main container 999, init container root → writer set {0, 999}; mover 999 ≠ {999}
    // exactly, and root-owned files might be 0644 → Unknown (no group bridge), not False.
    let mut p = pod("app-0", "ns", Some(999), None, "data");
    p.spec.as_mut().unwrap().init_containers = Some(vec![Container {
        name: "init".into(),
        security_context: Some(sc(Some(0), None, Some(false))),
        ..Default::default()
    }]);
    let m = mover_identity(&sc(Some(999), None, Some(true)), None);
    let w = workload_identity(&p);
    assert!(w.writer_uids.contains(&0) && w.writer_uids.contains(&999));
    // mover 999 doesn't match the {0,999} set exactly, no shared group → LikelyIncompatible.
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::LikelyIncompatible { .. }
    ));
}

/// #254: the exact configuration `Source::readOnly: false` exists to enable must not
/// be reported as a near-certain failure.
#[test]
fn a_writable_source_with_an_fsgroup_softens_likely_incompatible_to_unknown() {
    // The workload writes as 1000 and shares no group with the mover. Read-only, that
    // is the textbook LikelyIncompatible — and it is the verdict a user gets today.
    let m = mover_identity(
        &sc(Some(65532), None, Some(true)),
        Some(&psc(None, Some(65532), vec![])),
    );
    let w = workload_identity(&pod("app-0", "ns", Some(1000), Some(1000), "data"));
    assert!(
        matches!(
            assess_read_compat(&m, std::slice::from_ref(&w), true),
            MoverReadCompat::LikelyIncompatible { .. }
        ),
        "read-only source: fsGroup grants nothing, so the mismatch stands"
    );
    // Writable, the kubelet MAY chgrp the whole tree to the mover's own fsGroup before
    // it reads, at which point who wrote the files stops mattering. Abstain.
    assert!(
        matches!(
            assess_read_compat(&m, std::slice::from_ref(&w), false),
            MoverReadCompat::Unknown {
                why: UnknownReason::FsGroupMayApply
            }
        ),
        "a writable source + an fsGroup invalidates the ownership comparison"
    );
}

/// The verdict is `Unknown`, never `Compatible` — whether the kubelet performs the walk
/// is not a property of the spec (CSIDriver `fsGroupPolicy: None`, or the default
/// `ReadWriteOnceWithFSType` skipping RWX; `fsGroupChangePolicy: OnRootMismatch`).
#[test]
fn a_writable_source_never_reaches_compatible_on_an_fsgroup_basis() {
    let m = mover_identity(
        &sc(Some(65532), None, Some(true)),
        Some(&psc(None, Some(65532), vec![])),
    );
    let w = workload_identity(&pod("app-0", "ns", Some(1000), Some(1000), "data"));
    assert!(!matches!(
        assess_read_compat(&m, &[w], false),
        MoverReadCompat::Compatible { .. }
    ));
}

/// The softening is keyed on the mover actually HAVING an fsGroup — without one there
/// is no walk to hope for, and a writable mount changes nothing.
#[test]
fn a_writable_source_without_an_fsgroup_still_reports_likely_incompatible() {
    let m = mover_identity(&sc(Some(65532), None, Some(true)), None);
    let w = workload_identity(&pod("app-0", "ns", Some(1000), Some(1000), "data"));
    assert!(matches!(
        assess_read_compat(&m, &[w], false),
        MoverReadCompat::LikelyIncompatible { .. }
    ));
}

/// The fsGroup short-circuit sits AFTER the provable verdicts, so it can never mask a
/// real `Compatible` into an abstention.
#[test]
fn a_writable_source_does_not_mask_a_provable_compatible() {
    let root = mover_identity(
        &root_with(&["DAC_OVERRIDE"]),
        Some(&psc(None, Some(65532), vec![])),
    );
    let w = workload_identity(&pod("app-0", "ns", Some(1000), Some(1000), "data"));
    assert!(matches!(
        assess_read_compat(&root, std::slice::from_ref(&w), false),
        MoverReadCompat::Compatible {
            basis: CompatBasis::RootMover
        }
    ));
    // ...and an exact UID match likewise survives.
    let exact = mover_identity(
        &sc(Some(1000), None, Some(true)),
        Some(&psc(None, Some(65532), vec![])),
    );
    assert!(matches!(
        assess_read_compat(&exact, &[w], false),
        MoverReadCompat::Compatible {
            basis: CompatBasis::ExactUidMatch
        }
    ));
}

#[test]
fn unpinned_workload_writer_is_unknown() {
    // Container with no runAsUser and no pod-level UID → unpinned writer.
    let mut p = pod("x", "ns", None, None, "data");
    p.spec.as_mut().unwrap().containers[0].security_context = None;
    p.spec.as_mut().unwrap().security_context = None;
    let m = mover_identity(&sc(Some(65532), None, Some(true)), None);
    let w = workload_identity(&p);
    assert!(matches!(
        assess_read_compat(&m, &[w], true),
        MoverReadCompat::Unknown {
            why: UnknownReason::WorkloadUidUnpinned
        }
    ));
}

#[test]
fn verdict_is_independent_of_pod_order() {
    let m = mover_identity(&sc(Some(65532), None, Some(true)), None);
    let a = workload_identity(&pod("a", "ns", Some(999), None, "data"));
    let b = workload_identity(&pod("b", "ns", Some(1000), None, "data"));
    let forward = assess_read_compat(&m, &[a.clone(), b.clone()], true);
    let reversed = assess_read_compat(&m, &[b, a], true);
    assert_eq!(forward, reversed, "verdict must not depend on input order");
}

#[test]
fn pods_mounting_pvc_filters_by_claim() {
    let p1 = pod("p1", "ns", Some(1), None, "wanted");
    let p2 = pod("p2", "ns", Some(1), None, "other");
    let pods = vec![p1, p2];
    let found = pods_mounting_pvc(&pods, "wanted");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].metadata.name.as_deref(), Some("p1"));
}

#[test]
fn workload_identities_excludes_kopiur_movers() {
    // A kopiur mover pod mounts the source PVC too — it must never be treated as a
    // workload (else the mover compares against / inherits from itself).
    let workload = pod("pg-0", "db", Some(999), None, "data");
    let mut mover = pod("mover-x", "db", Some(65532), None, "data");
    mover.metadata.labels = Some(std::collections::BTreeMap::from([(
        crate::consts::MANAGED_BY_LABEL.to_string(),
        crate::consts::MANAGED_BY_VALUE.to_string(),
    )]));
    assert!(is_managed_by_kopiur(&mover) && !is_managed_by_kopiur(&workload));
    let ids = workload_identities(&[mover, workload], "data");
    assert_eq!(ids.len(), 1, "only the non-kopiur workload counts");
    assert_eq!(ids[0].name, "pg-0");
}
