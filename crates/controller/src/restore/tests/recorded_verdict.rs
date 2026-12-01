use super::*;

#[test]
fn recorded_verdict_uid_pinned_is_true_and_names_snapshot_uid_and_provenance() {
    let v = recorded_inherit_verdict(
        "app/pg-b1",
        Some(3001),
        RecordedSrc::Inherited,
        Some(3001),
        Some(65532),
    );
    assert!(v.ok);
    assert_eq!(v.reason, RECORDED_APPLIED_REASON);
    assert!(v.message.contains("app/pg-b1"), "{}", v.message);
    assert!(v.message.contains("uid 3001"), "{}", v.message);
    assert!(v.message.contains("`inherited`"), "{}", v.message);
    // Only src: inherited may claim the identity tracked the workload.
    assert!(v.message.contains("live workload"), "{}", v.message);
}

#[test]
fn recorded_verdict_explicit_provenance_never_claims_workload_tracking() {
    let v = recorded_inherit_verdict("app/pg-b1", Some(3001), RecordedSrc::Explicit, None, None);
    assert!(v.ok);
    assert!(v.message.contains("`explicit`"), "{}", v.message);
    assert!(
        v.message.contains("never workload-derived"),
        "{}",
        v.message
    );
    assert!(
        !v.message.contains("identity the workload actually ran as"),
        "explicit provenance must not claim workload tracking: {}",
        v.message
    );

    let d = recorded_inherit_verdict("app/pg-b1", Some(3001), RecordedSrc::Defaults, None, None);
    assert!(d.message.contains("not from the workload"), "{}", d.message);
    let u = recorded_inherit_verdict("app/pg-b1", Some(3001), RecordedSrc::Unknown, None, None);
    assert!(u.message.contains("does not recognize"), "{}", u.message);
}

#[test]
fn recorded_verdict_baseline_only_meta_warns_recorded_pinned_no_uid() {
    use kopiur_api::common::MOVER_NONROOT_ID;
    // Nothing beyond the hardened baseline: no uid, no gid, fsGroup absent or the
    // hardened 65532 -> a no-op inherit must NOT report a positive condition.
    for fs in [None, Some(MOVER_NONROOT_ID)] {
        let v = recorded_inherit_verdict("app/pg-b1", None, RecordedSrc::Defaults, None, fs);
        assert!(!v.ok, "fsGroup {fs:?} is baseline");
        assert_eq!(v.reason, RECORDED_PINNED_NO_UID_REASON);
        assert!(v.message.contains("app/pg-b1"), "{}", v.message);
        assert!(v.message.contains("65532"), "{}", v.message);
        assert!(v.message.contains("runAsUser"), "fix named: {}", v.message);
    }
}

#[test]
fn recorded_verdict_non_baseline_group_only_is_true() {
    // fsGroup-only beyond the baseline: the blessed FsGroupMatch restore shape.
    let v = recorded_inherit_verdict("app/pg-b1", None, RecordedSrc::Inherited, None, Some(2000));
    assert!(v.ok, "{}", v.message);
    assert_eq!(v.reason, RECORDED_APPLIED_REASON);
    assert!(v.message.contains("fsGroup 2000"), "{}", v.message);
    // gid-only is a real contribution too (group-readable data).
    let g = recorded_inherit_verdict("app/pg-b1", None, RecordedSrc::Explicit, Some(1000), None);
    assert!(g.ok, "{}", g.message);
    assert!(g.message.contains("gid 1000"), "{}", g.message);
}

#[test]
fn recorded_verdict_root_uid_makes_the_elevation_visible() {
    // §3.4: a recorded uid 0 must be auditable from the condition text alone —
    // name ROOT, the snapshot it came from, and the forgeability of the record.
    let v = recorded_inherit_verdict("app/pg-b1", Some(0), RecordedSrc::Explicit, Some(0), None);
    assert!(v.ok, "{}", v.message);
    assert!(v.message.contains("root (uid 0)"), "{}", v.message);
    assert!(v.message.contains("app/pg-b1"), "{}", v.message);
    assert!(v.message.contains("forge"), "{}", v.message);
    assert!(v.message.contains("privileged movers"), "{}", v.message);
}

#[test]
fn absent_restore_target_pvc_stays_a_transient_race() {
    // #382 M5 per-caller mapping: the restore TARGET PVC was ensured moments
    // before the co-location read, so a 404 is a race — a transient
    // MissingDependency retry, never the Snapshot-side MissingSourcePvc
    // gate/deadline machinery.
    let err = restore_target_pvc_race_error("app", "restored-data");
    assert!(matches!(&err, Error::MissingDependency(_)), "{err:?}");
    assert_eq!(err.class(), crate::error::ErrorClass::Transient);
    assert!(err.to_string().contains("app/restored-data"));
    assert!(err.to_string().contains("retrying"));
}
