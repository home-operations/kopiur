use super::*;
use chrono::TimeZone;

fn req() -> SnapshotNowRequest {
    SnapshotNowRequest {
        policy: "nightly".into(),
        name: None,
        tags: vec![],
        deletion_policy: None,
        pin: false,
        description: None,
        failure_policy: None,
        repository: None,
    }
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 11, 3, 0, 12).unwrap()
}

#[test]
fn builds_a_minimal_manual_snapshot_with_canonical_labels() {
    let snap = build_snapshot(&req(), "media", at());
    // Round-trip the cluster's way: typed → JSON → typed.
    let wire = serde_json::to_value(&snap).unwrap();
    assert_eq!(wire["metadata"]["name"], "nightly-manual-20260611030012");
    assert_eq!(wire["metadata"]["namespace"], "media");
    assert_eq!(
        wire["metadata"]["labels"]["kopiur.home-operations.com/origin"],
        "manual"
    );
    assert_eq!(
        wire["metadata"]["labels"]["kopiur.home-operations.com/config"],
        "nightly"
    );
    assert_eq!(wire["spec"]["policyRef"]["name"], "nightly");
    // Unset options must be ABSENT on the wire, not null/false noise.
    for key in [
        "tags",
        "failurePolicy",
        "deletionPolicy",
        "pin",
        "description",
    ] {
        assert!(wire["spec"].get(key).is_none(), "{key} should be absent");
    }
    let reparsed: Snapshot = serde_json::from_value(wire).unwrap();
    assert_eq!(reparsed.spec, snap.spec);
}

#[test]
fn every_request_field_lands_in_the_spec() {
    // The restore-options-dropped bug class: each field must round-trip.
    let mut r = req();
    r.name = Some("pre-upgrade".into());
    r.tags = vec![("reason".into(), "pre-upgrade".into())];
    r.deletion_policy = Some(DeletionPolicy::Retain);
    r.pin = true;
    r.description = Some("pre-upgrade snapshot".into());
    r.failure_policy = Some(FailurePolicy {
        backoff_limit: Some(0),
        active_deadline_seconds: Some(120),
        pod_startup_deadline_seconds: None,
    });
    let wire = serde_json::to_value(build_snapshot(&r, "media", at())).unwrap();
    assert_eq!(wire["metadata"]["name"], "pre-upgrade");
    assert_eq!(wire["spec"]["tags"]["reason"], "pre-upgrade");
    assert_eq!(wire["spec"]["deletionPolicy"], "Retain");
    assert_eq!(wire["spec"]["pin"], true);
    assert_eq!(wire["spec"]["description"], "pre-upgrade snapshot");
    assert_eq!(wire["spec"]["failurePolicy"]["backoffLimit"], 0);
    assert_eq!(wire["spec"]["failurePolicy"]["activeDeadlineSeconds"], 120);
}

fn with_phase(phase: &str) -> Snapshot {
    let v = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s", "namespace": "media" },
        "spec": {},
        "status": { "phase": phase }
    });
    serde_json::from_value(v).unwrap()
}

#[test]
fn terminal_classification_is_exhaustive_and_correct() {
    assert!(terminal(&with_phase("Pending")).is_none());
    assert!(terminal(&with_phase("Running")).is_none());
    assert!(matches!(terminal(&with_phase("Succeeded")), Some(Ok(_))));
    assert!(matches!(terminal(&with_phase("Failed")), Some(Err(_))));
    assert!(matches!(terminal(&with_phase("Deleting")), Some(Err(_))));
}

#[test]
fn success_summary_reports_id_size_duration() {
    let v = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s" },
        "spec": {},
        "status": {
            "phase": "Succeeded",
            "snapshot": { "kopiaSnapshotID": "abc123", "identity": { "username": "u", "hostname": "h" } },
            "stats": { "sizeBytes": 1536 },
            "timing": { "durationSeconds": 42 }
        }
    });
    let snap: Snapshot = serde_json::from_value(v).unwrap();
    assert_eq!(
        success_summary(&snap),
        "snapshot s succeeded: kopia id abc123, 1.5 KiB, took 42s\n"
    );
}

#[test]
fn failure_detail_includes_class_message_and_tails() {
    let v = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "s" },
        "spec": {},
        "status": {
            "phase": "Failed",
            "failure": {
                "kopiaErrorClass": "AuthFailure",
                "message": "credentials rejected; fix the Secret",
                "stderrTail": "access denied",
                "retryRecommended": false
            },
            "logTail": "last lines"
        }
    });
    let snap: Snapshot = serde_json::from_value(v).unwrap();
    let detail = failure_detail(&snap);
    assert!(detail.contains("snapshot s failed (AuthFailure): credentials rejected"));
    assert!(detail.contains("--- kopia stderr tail ---\naccess denied"));
    assert!(detail.contains("--- log tail ---\nlast lines"));
}

// --- multi-repo fan-out (#368): planned cells + the pin on the wire -----

fn multi_repo_policy() -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": {
            "repositories": [
                { "kind": "Repository", "name": "nas" },
                { "kind": "ClusterRepository", "name": "offsite" },
            ],
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    }))
    .expect("multi-repo policy fixture")
}

fn single_repo_policy() -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [ { "pvc": { "name": "data" } } ],
        }
    }))
    .expect("single-repo policy fixture")
}

/// A `stream`-source policy, as the API SERVER delivers it — schema defaults
/// (`readOnly`, `sourcePathStrategy`, `workloadExec.timeout`) materialized
/// onto the source, which a hand-built `Source` literal cannot reproduce.
fn stream_policy() -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [{
                "stream": {
                    "fileName": "postgres.sql",
                    "workloadExec": {
                        "podSelector": { "matchLabels": { "app": "postgres" } },
                        "command": ["sh", "-ec", "pg_dumpall"],
                        "timeout": "1h",
                    },
                },
                "readOnly": true,
                "sourcePathStrategy": "PvcName",
            }],
        }
    }))
    .expect("stream policy fixture")
}

#[test]
fn planned_cells_of_a_stream_policy_is_the_one_legacy_cell() {
    // The byte-identical contract this module claims: `snapshot now` mints
    // exactly what a `SnapshotSchedule` slot would, via the same `mint_cells`.
    // A `stream` source carries no `pvcSelector`, so it must land on the same
    // single unpinned cell a plain `pvc:` source does — no fan-out, no pin.
    // Pinned with a stream fixture because the source shapes reach
    // `expand_sources`/`mint_cells` through different arms, and a stream
    // source that accidentally fanned out would mint N children against ONE
    // kopia source path, where they would prune each other.
    let cells = planned_cells(&stream_policy(), "nightly", "base", None, None).unwrap();
    assert_eq!(cells.len(), 1, "a stream source never fans out");
    assert_eq!(cells[0].name, "base");
    assert!(
        cells[0].source.is_none() && cells[0].repository.is_none(),
        "the legacy cell is unpinned: {:?}",
        cells[0]
    );
    // Byte-identical to the plain-`pvc:` answer, which is the contract.
    assert_eq!(
        cells,
        planned_cells(&single_repo_policy(), "nightly", "base", None, None).unwrap()
    );

    // And the built Snapshot is the pre-fan-out shape: a bare policyRef, no
    // per-source pin on the wire.
    let snap = build_snapshot_for(&req(), "media", at(), Some(&cells[0]));
    let wire = serde_json::to_value(&snap).unwrap();
    assert_eq!(wire["metadata"]["name"], "base");
    assert!(
        wire["spec"]["source"].is_null(),
        "a stream child carries no source pin: {}",
        wire["spec"]
    );
}

#[test]
fn planned_cells_single_repo_is_the_one_legacy_cell() {
    let cells = planned_cells(&single_repo_policy(), "nightly", "base", None, None).unwrap();
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0].name, "base");
    assert!(cells[0].source.is_none() && cells[0].repository.is_none());
    // A repository restriction naming the single repo is accepted and
    // changes nothing.
    let restricted =
        planned_cells(&single_repo_policy(), "nightly", "base", None, Some("nas")).unwrap();
    assert_eq!(restricted, cells);
}

#[test]
fn planned_cells_multi_repo_crosses_and_restricts() {
    let all = planned_cells(&multi_repo_policy(), "nightly", "base", None, None).unwrap();
    assert_eq!(all.len(), 2, "one child per repository");
    assert!(all.iter().all(|c| c.repository.is_some()));

    let only_nas =
        planned_cells(&multi_repo_policy(), "nightly", "base", None, Some("nas")).unwrap();
    assert_eq!(only_nas.len(), 1);
    assert_eq!(only_nas[0].repository.as_ref().unwrap().name, "nas");
}

#[test]
fn planned_cells_refuses_an_unknown_repository_listing_valid_ones() {
    let err =
        planned_cells(&multi_repo_policy(), "nightly", "base", None, Some("typo")).unwrap_err();
    match err {
        OpsError::UnknownPolicyRepository {
            given,
            policy,
            valid,
        } => {
            assert_eq!(given, "typo");
            assert_eq!(policy, "nightly");
            assert_eq!(valid, "nas, offsite");
        }
        other => panic!("expected UnknownPolicyRepository, got {other:?}"),
    }
}

#[test]
fn a_pinned_cell_lands_spec_repository_on_the_wire() {
    let cells = planned_cells(&multi_repo_policy(), "nightly", "base", None, None).unwrap();
    let nas_cell = cells
        .iter()
        .find(|c| c.repository.as_ref().unwrap().name == "nas")
        .unwrap();
    let snap = build_snapshot_for(&req(), "media", at(), Some(nas_cell));
    let wire = serde_json::to_value(&snap).unwrap();
    assert_eq!(wire["metadata"]["name"], nas_cell.name);
    // The pin is stamped NORMALIZED: the namespaced member carries the
    // policy's namespace explicitly.
    assert_eq!(
        wire["spec"]["repository"],
        serde_json::json!({ "kind": "Repository", "name": "nas", "namespace": "media" })
    );
    // Manual children keep the manual origin + config labels.
    assert_eq!(
        wire["metadata"]["labels"]["kopiur.home-operations.com/origin"],
        "manual"
    );
}

// --- pvcSelector namespace scope (X-2): the operator's rule, shared ---------

#[tokio::test]
async fn a_foreign_match_names_selector_is_refused_without_listing() {
    let policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [ { "pvcSelector": {
                "namespaceSelector": { "matchNames": ["media", "other"] },
            } } ],
        }
    }))
    .expect("selector policy fixture");
    let log = crate::testutil::RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), |method, path| {
        panic!("a refused selector must not reach the apiserver: {method} {path}")
    });
    let ctx = OpsCtx {
        client,
        namespace: "media".to_string(),
        scope: crate::ctx::Scope::Namespace("media".to_string()),
        field_manager: "kopiur-test".to_string(),
    };
    let err = plan_snapshots(&ctx, &req(), &policy, "media", at())
        .await
        .expect_err("a foreign matchNames must be refused");
    // A validation refusal, not an admission denial: no webhook was consulted.
    let OpsError::PolicyInvalid {
        policy: name,
        namespace,
        source,
    } = &err
    else {
        panic!("expected the validation refusal, got {err:?}");
    };
    assert_eq!(err.kind(), crate::error::OpsErrorKind::Invalid);
    assert_eq!((name.as_str(), namespace.as_str()), ("nightly", "media"));
    assert_eq!(
        source.as_ref(),
        &kopiur_api::expand::pvc_selector_namespaces(
            "media",
            policy.spec.sources[0].pvc_selector.as_ref().unwrap()
        )
        .unwrap_err()
    );
    // What / why / fix, without claiming a webhook rejected anything.
    let message = err.to_string();
    assert!(
        message.starts_with("SnapshotPolicy nightly in namespace media cannot be run: "),
        "{message}"
    );
    assert!(message.contains("\"other\""), "{message}");
    assert!(message.contains("Fix: "), "{message}");
    assert!(!message.contains("admission webhook"), "{message}");
    assert!(log.lock().unwrap().is_empty(), "no PVC list was issued");
}

#[test]
fn a_long_policy_name_yields_a_job_sized_default_snapshot_name() {
    // #887: the manual-run default name is also the Snapshot's Job name stem.
    let r = SnapshotNowRequest {
        policy: "p".repeat(60),
        ..req()
    };
    let snap = build_snapshot(&r, "media", at());
    let name = snap.metadata.name.expect("a default name");
    assert!(
        name.len() <= kopiur_api::consts::JOB_NAME_MAX,
        "{name} is {} chars",
        name.len()
    );
    assert!(name.ends_with("-manual-20260611030012"), "{name}");
}
