use super::*;
use api::error::ScheduleError;

// --- replication run-now annotation ------------------------------------------

/// A bare object carrying only the annotations under test — the exact
/// surface `refuse_malformed_run_annotation` reads.
fn annotated_object(annotations: Value) -> DynamicObject {
    serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "RepositoryReplication",
        "metadata": { "name": "offsite", "namespace": "media", "annotations": annotations },
    }))
    .expect("a DynamicObject with annotations")
}

#[test]
fn a_replication_without_a_run_annotation_is_admitted() {
    for annotations in [json!({}), json!({ "other": "value" })] {
        assert!(
            refuse_malformed_run_annotation(
                &annotated_object(annotations),
                REPOSITORY_REPLICATION_RUN_COMMAND
            )
            .is_ok()
        );
    }
    // No annotations map at all.
    let bare: DynamicObject = serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotReplication",
        "metadata": { "name": "offsite", "namespace": "media" },
    }))
    .expect("a DynamicObject without annotations");
    assert!(refuse_malformed_run_annotation(&bare, SNAPSHOT_REPLICATION_RUN_COMMAND).is_ok());
}

#[test]
fn a_well_formed_run_request_is_admitted() {
    let obj = annotated_object(json!({
        api::consts::RUN_REQUESTED_ANNOTATION: "2026-06-11T12:00:00Z"
    }));
    assert!(refuse_malformed_run_annotation(&obj, REPOSITORY_REPLICATION_RUN_COMMAND).is_ok());
}

#[test]
fn a_malformed_run_request_is_refused_with_this_kinds_fix_hint() {
    let obj = annotated_object(json!({
        api::consts::RUN_REQUESTED_ANNOTATION: "yesterday"
    }));
    for (command, want) in [
        (REPOSITORY_REPLICATION_RUN_COMMAND, "--kind repository"),
        (SNAPSHOT_REPLICATION_RUN_COMMAND, "--kind snapshot"),
    ] {
        let err = refuse_malformed_run_annotation(&obj, command)
            .expect_err("a typo'd timestamp must be refused at admission");
        // The shared error type, so the denial reads like every other one.
        let AdmissionError::Invalid(errs) = &err else {
            panic!("expected Invalid, got {err:?}");
        };
        assert!(
            matches!(
                errs.as_slice(),
                [ValidationError::Schedule(
                    ScheduleError::InvalidRunAnnotation { .. }
                )]
            ),
            "{errs:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains("must be an RFC3339 timestamp"), "{msg}");
        assert!(msg.contains(want), "{msg}");
    }
}
