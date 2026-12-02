use super::*;

/// A staged-PVC name held by another Snapshot's claim: wait while that claim
/// is going away, fail when it is not (nothing this run does frees the name).
#[test]
fn a_foreign_staged_claim_is_waited_out_only_while_it_is_terminating() {
    let mut foreign = PersistentVolumeClaim::default();
    match foreign_stage_outcome(&foreign, "kopiur-system", "nightly-abc-src") {
        StagingOutcome::Failed { reason, message } => {
            assert_eq!(reason, crate::io::central::REASON_CENTRAL_NAME_CONFLICT);
            assert!(
                message.contains("kopiur-system/nightly-abc-src"),
                "{message}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    foreign.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
        ));
    assert!(matches!(
        foreign_stage_outcome(&foreign, "kopiur-system", "nightly-abc-src"),
        StagingOutcome::Waiting { .. }
    ));
}

// --- decide_class ---

#[test]
fn decide_class_explicit_wins_when_present() {
    let classes = [class("csi-a", "ebs.csi.aws.com", false)];
    assert_eq!(
        decide_class(&classes, "ebs.csi.aws.com", Some("csi-a")),
        ClassDecision::Use("csi-a".into())
    );
    assert_eq!(
        decide_class(&classes, "ebs.csi.aws.com", Some("nope")),
        ClassDecision::ExplicitNotFound("nope".into())
    );
}

#[test]
fn decide_class_treats_a_blank_explicit_name_as_unset() {
    let driver = "ebs.csi.aws.com";
    let classes = [class("csi-a", driver, false)];

    // A GitOps-templated `volumeSnapshotClassName: ${VAR}` renders empty when the
    // variable is undefined. No VolumeSnapshotClass can be named "", so an empty or
    // whitespace-only value is "unset", not "an explicit class that is missing" —
    // otherwise the user gets the nonsense message "volumeSnapshotClassName `` does
    // not exist" instead of the auto-selection they asked for.
    for blank in ["", "   ", "\n\t "] {
        assert_eq!(
            decide_class(&classes, driver, Some(blank)),
            ClassDecision::Use("csi-a".into()),
            "blank name {blank:?} should auto-select, not report a missing class"
        );
    }

    // Blank normalizes *before* the explicit branch, so the genuinely-useful
    // "name one explicitly" diagnostic still wins over ExplicitNotFound("").
    let ambiguous = [class("a", driver, false), class("b", driver, false)];
    assert!(matches!(
        decide_class(&ambiguous, driver, Some("")),
        ClassDecision::Ambiguous { .. }
    ));

    // A padded name still resolves, and the padding never reaches the
    // VolumeSnapshot's spec.volumeSnapshotClassName.
    assert_eq!(
        decide_class(&classes, driver, Some("  csi-a  ")),
        ClassDecision::Use("csi-a".into())
    );

    // Regression guard: a real, genuinely-absent name is still reported as missing.
    assert_eq!(
        decide_class(&classes, driver, Some("nope")),
        ClassDecision::ExplicitNotFound("nope".into())
    );
}

#[test]
fn decide_class_single_match_is_used() {
    let classes = [
        class("csi-a", "ebs.csi.aws.com", false),
        class("other", "pd.csi.storage.gke.io", false),
    ];
    assert_eq!(
        decide_class(&classes, "ebs.csi.aws.com", None),
        ClassDecision::Use("csi-a".into())
    );
}

#[test]
fn decide_class_no_match_for_driver() {
    let classes = [class("csi-a", "ebs.csi.aws.com", false)];
    assert_eq!(
        decide_class(&classes, "zfs.csi.openebs.io", None),
        ClassDecision::NoneForDriver("zfs.csi.openebs.io".into())
    );
    // Empty cluster.
    assert_eq!(
        decide_class(&[], "any", None),
        ClassDecision::NoneForDriver("any".into())
    );
}

#[test]
fn decide_class_many_picks_unique_default_else_ambiguous() {
    let driver = "rbd.csi.ceph.com";
    let many = [
        class("a", driver, false),
        class("b", driver, true),
        class("c", driver, false),
    ];
    assert_eq!(
        decide_class(&many, driver, None),
        ClassDecision::Use("b".into())
    );
    // No default among several → ambiguous.
    let no_default = [class("a", driver, false), class("b", driver, false)];
    match decide_class(&no_default, driver, None) {
        ClassDecision::Ambiguous { candidates, .. } => {
            assert_eq!(candidates, vec!["a".to_string(), "b".to_string()])
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
    // Two defaults → also ambiguous (no unique default).
    let two_defaults = [class("a", driver, true), class("b", driver, true)];
    assert!(matches!(
        decide_class(&two_defaults, driver, None),
        ClassDecision::Ambiguous { .. }
    ));
}

// --- staged_child_name ---

#[test]
fn staged_names_are_deterministic_and_bounded() {
    assert_eq!(volume_snapshot_name("db"), "db-snap");
    assert_eq!(staged_pvc_name("db"), "db-src");
    let long = "a".repeat(80);
    let n = staged_pvc_name(&long);
    assert!(n.len() <= MAX_NAME_LEN, "bounded to 63: {} ", n.len());
    assert!(n.ends_with("-src"));
    // Deterministic.
    assert_eq!(staged_pvc_name(&long), n);
}
