use super::*;

fn block(class: KopiaErrorClass, op: Option<KopiaOp>) -> FailureBlock {
    FailureBlock {
        kopia_error_class: class.as_str().to_string(),
        message: "m".into(),
        stderr_tail: None,
        exit_code: Some(1),
        retry_recommended: true,
        op: op.map(|o| o.as_str().to_string()),
    }
}

#[test]
fn no_failure_block_is_no_evidence_not_an_outage() {
    // The retry decision must never read "the mover said nothing" as "the
    // repository was unreachable".
    assert_eq!(failure_shape(None), FailureShape::NoEvidence);
}

#[test]
fn an_outage_before_the_write_is_unreachable() {
    for op in [
        KopiaOp::RepositoryConnect,
        KopiaOp::RestoreSnapshotList,
        KopiaOp::RestorePathProbe,
    ] {
        assert_eq!(
            failure_shape(Some(&block(
                KopiaErrorClass::RepositoryUnavailable,
                Some(op)
            ))),
            FailureShape::RepositoryUnreachable,
            "{op:?}"
        );
    }
}

#[test]
fn an_outage_during_or_at_an_unplaced_op_is_mid_write() {
    assert_eq!(
        failure_shape(Some(&block(
            KopiaErrorClass::RepositoryUnavailable,
            Some(KopiaOp::SnapshotRestore)
        ))),
        FailureShape::RepositoryLostMidWrite
    );
    // No op, or one a newer mover reports: assume the target may be dirty.
    assert_eq!(
        failure_shape(Some(&block(KopiaErrorClass::RepositoryUnavailable, None))),
        FailureShape::RepositoryLostMidWrite
    );
    let mut newer = block(KopiaErrorClass::RepositoryUnavailable, None);
    newer.op = Some("some future op".into());
    assert_eq!(
        failure_shape(Some(&newer)),
        FailureShape::RepositoryLostMidWrite
    );
}

#[test]
fn a_connect_failure_of_another_class_is_not_an_outage() {
    for class in [KopiaErrorClass::AuthFailure, KopiaErrorClass::NotFound] {
        assert_eq!(
            failure_shape(Some(&block(class, Some(KopiaOp::RepositoryConnect)))),
            FailureShape::RepositoryOther,
            "{class:?}"
        );
    }
}

#[test]
fn a_source_or_target_failure_is_other() {
    assert_eq!(
        failure_shape(Some(&block(
            KopiaErrorClass::NotFound,
            Some(KopiaOp::SnapshotCreate)
        ))),
        FailureShape::Other
    );
    assert_eq!(
        failure_shape(Some(&block(KopiaErrorClass::NotFound, None))),
        FailureShape::Other
    );
}

#[test]
fn only_a_failure_placed_outside_the_repository_skips_the_nudge() {
    for (shape, nudges) in [
        (FailureShape::NoEvidence, true),
        (FailureShape::RepositoryUnreachable, true),
        (FailureShape::RepositoryLostMidWrite, true),
        (FailureShape::RepositoryOther, true),
        (FailureShape::Other, false),
    ] {
        assert_eq!(shape.nudges_repository(), nudges, "{shape:?}");
    }
}
