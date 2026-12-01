use super::*;

// --- restore-direction ---

#[test]
fn restore_absent_consumer_is_unknown() {
    let m = mover_write_identity(&sc(Some(65532), None, Some(true)), None);
    assert!(matches!(
        assess_restore_compat(&m, None),
        RestoreWriteCompat::Unknown {
            why: RestoreUnknown::ConsumerAbsent
        }
    ));
}

#[test]
fn restore_uid_ownership_is_compatible() {
    let m = mover_write_identity(&sc(Some(2000), None, Some(true)), None);
    let w = workload_identity(&pod("app", "ns", Some(2000), None, "data"));
    assert!(matches!(
        assess_restore_compat(&m, Some(&w)),
        RestoreWriteCompat::Compatible {
            basis: RestoreBasis::WorkloadOwnsFiles
        }
    ));
}

#[test]
fn restore_fsgroup_match_is_compatible() {
    // Mover writes as 65532 with fsGroup 2500; future workload runs as 1000 with fsGroup
    // 2500 → on a fresh RW volume the kubelet setgid-owns to 2500 → group-readable.
    let m = mover_write_identity(
        &sc(Some(65532), None, Some(true)),
        Some(&psc(None, Some(2500), vec![])),
    );
    let w = workload_identity(&pod("app", "ns", Some(1000), Some(2500), "data"));
    assert!(matches!(
        assess_restore_compat(&m, Some(&w)),
        RestoreWriteCompat::Compatible {
            basis: RestoreBasis::FsGroupMatch
        }
    ));
}

#[test]
fn restore_disjoint_uid_and_fsgroup_is_likely_incompatible() {
    let m = mover_write_identity(
        &sc(Some(65532), None, Some(true)),
        Some(&psc(None, Some(65532), vec![])),
    );
    let w = workload_identity(&pod("app", "ns", Some(1000), Some(2500), "data"));
    assert!(matches!(
        assess_restore_compat(&m, Some(&w)),
        RestoreWriteCompat::LikelyIncompatible { .. }
    ));
}
