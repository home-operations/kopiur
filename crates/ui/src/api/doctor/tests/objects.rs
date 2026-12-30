//! The objects a check found, onto the wire: the kinds the console knows and
//! the ones it does not.

use super::*;

/// The objects a check names travel one per entry, so the console can
/// point at each instead of re-reading the sentence.
#[test]
fn a_check_carries_each_object_it_names() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-09-08T11:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let row = view_check(&CheckResult::with_denials(
        DoctorCheck::RecentFailures,
        Outcome::Fail {
            what: "1 failed".into(),
            why: "it did not happen".into(),
            fix: "look".into(),
        },
        vec![
            ObjectFinding {
                kind: FindingKind::Snapshot,
                namespace: Some("media".into()),
                name: "nightly-1".into(),
                severity: FindingSeverity::Fail,
                message: "source PVC missing".into(),
                fix: None,
                at: Some(at),
            },
            ObjectFinding {
                kind: FindingKind::ClusterRepository,
                namespace: None,
                name: "shared".into(),
                severity: FindingSeverity::Warn,
                message: "read-only".into(),
                fix: Some("switch it back".into()),
                at: None,
            },
        ],
        Vec::new(),
    ));
    assert_eq!(
        row.objects,
        vec![
            DoctorObjectView {
                kind: ObjectKind::Snapshot,
                namespace: Some("media".into()),
                name: "nightly-1".into(),
                failing: true,
                message: "source PVC missing".into(),
                fix: None,
                at: Some("2026-09-08T11:00:00+00:00".into()),
            },
            DoctorObjectView {
                kind: ObjectKind::ClusterRepository,
                namespace: None,
                name: "shared".into(),
                failing: false,
                message: "read-only".into(),
                fix: Some("switch it back".into()),
                at: None,
            },
        ]
    );
}

/// A finding on a kind this build does not know is not an `ObjectFinding`, and
/// the console draws a check's objects *instead of* its sentence when the
/// sentence only repeats them. Left off the wire, that finding would be in
/// neither place.
#[test]
fn a_finding_on_a_kind_this_build_does_not_know_reaches_the_wire() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-09-08T11:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut result = CheckResult::new(
        DoctorCheck::RecentWarnings,
        Outcome::Warn("1 warning(s): Odd Teleport/media/nightly-1: beamed up".into()),
    );
    result.other_objects = vec![
        OtherObjectFinding {
            kind: "Teleport".into(),
            namespace: Some("media".into()),
            name: "nightly-1".into(),
            severity: FindingSeverity::Warn,
            message: "Odd: beamed up".into(),
            at: Some(at),
        },
        OtherObjectFinding {
            kind: "ClusterTeleport".into(),
            namespace: None,
            name: "hub".into(),
            severity: FindingSeverity::Fail,
            message: "down".into(),
            at: None,
        },
    ];
    let row = view_check(&result);
    assert!(row.objects.is_empty());
    assert_eq!(
        row.other_objects,
        vec![
            DoctorOtherObjectView {
                kind: "Teleport".into(),
                namespace: Some("media".into()),
                name: "nightly-1".into(),
                failing: false,
                message: "Odd: beamed up".into(),
                at: Some("2026-09-08T11:00:00+00:00".into()),
            },
            DoctorOtherObjectView {
                kind: "ClusterTeleport".into(),
                namespace: None,
                name: "hub".into(),
                failing: true,
                message: "down".into(),
                at: None,
            },
        ]
    );
    // On the wire under its camelCase name, and present (empty) on a check
    // with none, so an older bundle and a newer one read the same shape.
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["otherObjects"][0]["kind"], "Teleport");
    let plain = serde_json::to_value(view_check(&CheckResult::new(
        DoctorCheck::CrdsInstalled,
        Outcome::Pass,
    )))
    .unwrap();
    assert_eq!(plain["otherObjects"], serde_json::json!([]));
}
