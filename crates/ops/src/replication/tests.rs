use super::*;

fn repl(manual: Option<serde_json::Value>) -> RepositoryReplication {
    let mut status = serde_json::json!({});
    if let Some(m) = manual {
        status["manualRun"] = m;
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "RepositoryReplication",
        "metadata": { "name": "offsite", "namespace": "media" },
        "spec": {
            "sourceRef": { "kind": "Repository", "name": "nas" },
            "destination": { "s3": { "bucket": "mirror" } },
            "schedule": { "cron": "0 5 * * *" }
        },
        "status": status,
    }))
    .expect("a RepositoryReplication")
}

const RAW: &str = "2026-06-11T12:00:00Z";

#[test]
fn run_patch_sets_only_the_run_requested_annotation() {
    // A replication has no run-mode; writing one would be meaningless at
    // best and, on an object that also carries a Maintenance-style value,
    // confusing at worst.
    let p = run_patch(RAW);
    let annotations = p["metadata"]["annotations"]
        .as_object()
        .expect("annotations object");
    assert_eq!(annotations.len(), 1, "{annotations:?}");
    assert_eq!(annotations[RUN_REQUESTED_ANNOTATION], RAW);
}

#[test]
fn answered_matches_only_this_request_and_is_exhaustive() {
    // Nothing recorded yet.
    assert!(answered(&repl(None), RAW).is_none());
    assert!(
        answered(&repl(Some(serde_json::json!({ "requestedAt": RAW }))), RAW).is_none(),
        "a requestedAt with no phase is not an answer"
    );
    // A DIFFERENT request's outcome answers nothing.
    assert!(
        answered(
            &repl(Some(
                serde_json::json!({ "requestedAt": "2026-06-11T13:00:00Z", "phase": "Succeeded" })
            )),
            RAW
        )
        .is_none()
    );
    // Not-yet-terminal phases keep the wait alive — including `Pending`
    // (suspended) and a phase from a NEWER operator.
    for phase in ["Pending", "Running", "Verifying"] {
        assert!(
            answered(
                &repl(Some(
                    serde_json::json!({ "requestedAt": RAW, "phase": phase })
                )),
                RAW
            )
            .is_none(),
            "{phase} must not resolve the wait"
        );
    }
    // Terminal outcomes resolve it, each on its own side.
    assert!(
        answered(
            &repl(Some(
                serde_json::json!({ "requestedAt": RAW, "phase": "Succeeded" })
            )),
            RAW
        )
        .is_some_and(|r| r.is_ok())
    );
    assert!(
        answered(
            &repl(Some(
                serde_json::json!({ "requestedAt": RAW, "phase": "Failed" })
            )),
            RAW
        )
        .is_some_and(|r| r.is_err())
    );
}

#[test]
fn failure_detail_names_the_condition_and_how_to_reach_the_logs() {
    let mut r = repl(Some(
        serde_json::json!({ "requestedAt": RAW, "phase": "Failed" }),
    ));
    r.status.as_mut().unwrap().conditions = vec![Condition {
        type_: "Ready".into(),
        status: "False".into(),
        reason: "ReplicationFailed".into(),
        message: "requested replication Job failed; see the Job/pod logs".into(),
        last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            "2026-06-11T12:00:00Z".parse().unwrap(),
        ),
        observed_generation: None,
    }];
    let out = failure_detail(&r, "offsite", RAW);
    assert!(out.contains("RepositoryReplication offsite"), "{out}");
    assert!(out.contains(RAW), "{out}");
    assert!(out.contains("ReplicationFailed"), "{out}");
    assert!(
        out.contains("kopiur.home-operations.com/replication=offsite"),
        "{out}"
    );
    // With no False condition it still reports the failure, just without detail.
    let bare = repl(Some(
        serde_json::json!({ "requestedAt": RAW, "phase": "Failed" }),
    ));
    assert!(failure_detail(&bare, "offsite", RAW).contains("failed"));
}

#[test]
fn each_kind_points_at_its_own_job_label() {
    // The labels are the API's, not a copy — a controller-side rename must
    // move this hint with it, which is the whole reason they live there.
    assert_eq!(
        RepositoryReplication::INSTANCE_LABEL,
        kopiur_api::consts::REPLICATION_LABEL
    );
    assert_eq!(
        SnapshotReplication::INSTANCE_LABEL,
        kopiur_api::consts::SNAPSHOT_REPLICATION_LABEL
    );
    assert_ne!(
        RepositoryReplication::INSTANCE_LABEL,
        SnapshotReplication::INSTANCE_LABEL,
        "the two kinds must never point at one label"
    );
}

#[test]
fn the_logs_hint_for_a_long_name_selects_the_bounded_label_value() {
    // #887: the controller stamps `label_value(name)`; a hint quoting the raw
    // 100-char name would be an invalid selector that finds nothing.
    let long = "r".repeat(100);
    let out = failure_detail(&repl(None), &long, RAW);
    let want = format!(
        "{}={}",
        kopiur_api::consts::REPLICATION_LABEL,
        kopiur_api::naming::label_value(&long)
    );
    assert!(out.contains(&want), "{out}");
}
