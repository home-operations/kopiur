use super::*;

#[test]
fn manual_run_phase_all_covers_every_variant_uniquely() {
    // `ManualRunPhase` was the one phase enum with no `PhaseLabel` impl, so
    // nothing could enumerate it. Same tripwire as the other phases: every
    // variant in ALL, unique non-empty labels, and the label string equal to
    // the serde encoding (this phase is written to `status.manualRun.phase`,
    // so a label that drifts from the wire value would mislabel metrics and
    // any CLI rendering).
    let labels: Vec<&str> = ManualRunPhase::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(ManualRunPhase::ALL.len(), 3);
    assert!(labels.iter().all(|l| !l.is_empty()));
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), labels.len(), "phase labels must be unique");
    for p in ManualRunPhase::ALL {
        assert_eq!(
            serde_json::to_value(p).expect("serialize"),
            p.label(),
            "{p:?}"
        );
    }
}

#[test]
fn manual_run_status_roundtrips_camel_case_and_nulls_a_missing_completion() {
    // Parsed the cluster's way (YAML -> serde_json::Value -> typed), which
    // is the only path that proves the camelCase wire names land.
    let status: MaintenanceStatus = from_yaml(
        "manualRun:\n  requestedAt: 2026-06-11T12:00:00Z\n  mode: full\n  phase: Succeeded\n  completedAt: 2026-06-11T12:01:42Z\n",
    );
    let manual = status.manual_run.expect("manualRun decodes");
    assert_eq!(manual.requested_at.as_deref(), Some("2026-06-11T12:00:00Z"));
    assert_eq!(manual.mode, Some(ManualRunMode::Full));
    assert_eq!(manual.phase, Some(ManualRunPhase::Succeeded));
    assert_eq!(manual.completed_at.as_deref(), Some("2026-06-11T12:01:42Z"));
    let json = serde_json::to_value(&manual).unwrap();
    assert_eq!(json["requestedAt"], "2026-06-11T12:00:00Z");
    assert_eq!(json["mode"], "full");
    assert_eq!(json["phase"], "Succeeded");
    assert_eq!(json["completedAt"], "2026-06-11T12:01:42Z");

    // #394: a non-terminal run emits an EXPLICIT null completedAt, so the
    // merge-patch clears the previous run's stamp rather than leaving it
    // standing over a fresh `Running`. Whether the apiserver deletes the key
    // or stores the null, it decodes back to `None`.
    let running = serde_json::to_value(ManualRunStatus {
        requested_at: Some("2026-06-11T13:00:00Z".into()),
        mode: Some(ManualRunMode::Quick),
        phase: Some(ManualRunPhase::Running),
        completed_at: None,
    })
    .unwrap();
    assert_eq!(
        running,
        serde_json::json!({
            "requestedAt": "2026-06-11T13:00:00Z",
            "mode": "quick",
            "phase": "Running",
            "completedAt": null,
        })
    );
    // The explicit null reads back as "no completion instant".
    let back: ManualRunStatus = serde_json::from_value(running).unwrap();
    assert!(back.completed_at.is_none());
    assert_eq!(
        serde_json::to_value(ManualRunStatus::default()).unwrap(),
        serde_json::json!({ "completedAt": null })
    );

    // A status that never requested a run still has NO manualRun key —
    // the parent field keeps its own skip_serializing_if.
    let never: MaintenanceStatus = from_yaml("observedGeneration: 3\n");
    assert!(never.manual_run.is_none());
    assert!(
        serde_json::to_value(&never)
            .unwrap()
            .get("manualRun")
            .is_none()
    );
}

#[test]
fn parse_run_annotations_covers_ok_default_and_garbage() {
    use std::collections::BTreeMap;
    assert_eq!(parse_run_annotations(None), Ok(None));
    let mut a = BTreeMap::new();
    a.insert(
        crate::consts::RUN_REQUESTED_ANNOTATION.to_string(),
        "2026-06-11T12:00:00Z".to_string(),
    );
    let (_, mode) = parse_run_annotations(Some(&a)).unwrap().unwrap();
    assert_eq!(mode, ManualRunMode::Quick, "mode defaults to quick");
    a.insert(
        crate::consts::RUN_MODE_ANNOTATION.to_string(),
        "full".to_string(),
    );
    let (_, mode) = parse_run_annotations(Some(&a)).unwrap().unwrap();
    assert_eq!(mode, ManualRunMode::Full);
    a.insert(
        crate::consts::RUN_REQUESTED_ANNOTATION.to_string(),
        "yesterday".to_string(),
    );
    let err = parse_run_annotations(Some(&a)).unwrap_err();
    assert!(err.contains("must be an RFC3339 timestamp"), "{err}");
    assert!(err.contains("kubectl kopiur maintenance run"), "{err}");
}

#[test]
fn manual_run_mode_parses_exact_lowercase_and_defaults_to_quick() {
    assert_eq!(ManualRunMode::default(), ManualRunMode::Quick);
    assert_eq!(ManualRunMode::parse("quick"), Some(ManualRunMode::Quick));
    assert_eq!(ManualRunMode::parse("full"), Some(ManualRunMode::Full));
    assert_eq!(ManualRunMode::parse("FULL"), None); // exact, lowercase only
    assert_eq!(serde_json::to_value(ManualRunMode::Quick).unwrap(), "quick");
}
