use super::*;

/// Kubernetes keeps a deleted PVC (`Terminating`) while any pod object
/// references it, and a finished mover pod stays for the TTL of its Job, one
/// hour by default. A live cluster showed the result: the cache claim was
/// deleted and stayed, and every run in that hour used a per-run volume. So the
/// pods of the FINISHED Jobs that mounted the claim are deleted first. The Job
/// stays, and a Job of another claim is not touched.
#[tokio::test]
async fn the_finished_mover_pods_that_hold_a_claim_are_deleted_before_it() {
    let complete = serde_json::json!([{ "type": "Complete", "status": "True" }]);
    let mut other = job_mounting("billing", "some-other-claim", complete.clone());
    other["metadata"]["name"] = "other-mover".into();
    let (outcome, log) = one_pass(World {
        everywhere: vec![retired(predecessor_claim(), LONG_AGO)],
        jobs: vec![job_mounting("billing", "kopiur-cache-pg", complete), other],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 1, "{log:?}");
    let position = |method: &str, needle: &str| {
        log.iter()
            .position(|l| l.starts_with(method) && l.contains(needle))
            .unwrap_or_else(|| panic!("no {method} {needle} in {log:?}"))
    };
    let pod_deleted = position("DELETE", "/namespaces/billing/pods/mover-abcde");
    assert!(
        log[pod_deleted].contains(r#""preconditions":{"uid":"pod-uid"}"#),
        "exactly the listed pod is deleted: {}",
        log[pod_deleted]
    );
    assert!(
        pod_deleted < position("DELETE", PREDECESSOR),
        "the pod goes before the claim: {log:?}"
    );
    // A Job that took the name of the finished one gives its pods the same
    // label. Its pod is not of the Job that was judged, so it stays.
    assert!(
        !log.iter()
            .any(|l| l.starts_with("DELETE") && l.contains("mover-fresh")),
        "a pod of another Job with the same name is kept: {log:?}"
    );
    // Only the pods of the Job that mounted this claim were asked for.
    let pod_lists: Vec<&String> = log
        .iter()
        .filter(|l| l.starts_with("GET") && l.contains("/pods"))
        .collect();
    assert_eq!(pod_lists.len(), 1, "{log:?}");
    assert!(
        !log.iter()
            .any(|l| l.starts_with("DELETE") && l.contains("/jobs/")),
        "the Job itself is kept: {log:?}"
    );
}

/// #784: the pods that held a claim are deleted in the pass that deletes the
/// claim, and the volume is detached only after they are gone. A PV released
/// before that makes the CSI provisioner log `VolumeFailedDelete`, so a bound
/// claim whose PV a `VolumeAttachment` still names is kept for a later pass,
/// with the start of the wait stamped on it. The attachment of another PV does
/// not hold it.
#[tokio::test]
async fn a_retired_claim_waits_for_its_volume_to_detach() {
    let mut bound = retired(predecessor_claim(), LONG_AGO);
    bound["spec"] = serde_json::json!({ "volumeName": "pv-cache" });
    let (outcome, log) = one_pass(World {
        everywhere: vec![bound.clone()],
        attached: vec!["pv-cache"],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 0, "{log:?}");
    assert!(with_method(&log, "DELETE").is_empty(), "{log:?}");
    let patches = with_method(&log, "PATCH");
    assert_eq!(patches.len(), 1, "{log:?}");
    assert!(
        patches[0].contains(PREDECESSOR)
            && patches[0].contains(crate::consts::DETACH_WAIT_STARTED_ANNOTATION)
            && patches[0].contains(r#""uid":"pvc-predecessor""#),
        "the wait is stamped on the claim that was read: {}",
        patches[0]
    );

    let (outcome, log) = one_pass(World {
        everywhere: vec![bound.clone()],
        attached: vec!["pv-other"],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 1, "{log:?}");

    // The wait is bounded: a claim stamped long ago goes even while attached.
    bound["metadata"]["annotations"][crate::consts::DETACH_WAIT_STARTED_ANNOTATION] =
        LONG_AGO.into();
    let (outcome, log) = one_pass(World {
        everywhere: vec![bound],
        attached: vec!["pv-cache"],
        ..World::default()
    })
    .await;
    assert_eq!(outcome.retired, 1, "{log:?}");
}

/// Which Jobs keep a retired claim: only one that can still start a pod on it.
#[test]
fn only_an_unfinished_job_that_mounts_the_claim_keeps_it() {
    let job = |claim: &str, conditions: serde_json::Value| -> k8s_openapi::api::batch::v1::Job {
        serde_json::from_value(job_mounting("billing", claim, conditions)).expect("Job")
    };
    let done = |kind: &str| serde_json::json!([{ "type": kind, "status": "True" }]);
    // Running, or between two attempts.
    assert!(claim_has_a_job(&[job("c", serde_json::json!([]))], "c"));
    assert!(claim_has_a_job(
        &[job(
            "c",
            serde_json::json!([{ "type": "Failed", "status": "False" }])
        )],
        "c"
    ));
    // Finished either way: it starts no more pods.
    assert!(!claim_has_a_job(&[job("c", done("Complete"))], "c"));
    assert!(!claim_has_a_job(&[job("c", done("Failed"))], "c"));
    // A Job of another claim, and no Jobs at all.
    assert!(!claim_has_a_job(
        &[job("other", serde_json::json!([]))],
        "c"
    ));
    assert!(!claim_has_a_job(&[], "c"));
    // Being deleted: its pods go with it, and no new one starts.
    let mut deleting = job("c", serde_json::json!([]));
    deleting.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    assert!(!claim_has_a_job(&[deleting], "c"));

    // The finished Jobs of the claim are the ones whose pods still hold it.
    let mut finished = job("c", done("Complete"));
    finished.metadata.name = Some("done".into());
    let jobs = [
        finished,
        job("c", serde_json::json!([])),
        job("other", done("Failed")),
    ];
    let names: Vec<String> = finished_jobs_of_claim(&jobs, "c")
        .into_iter()
        .map(|job| job.name_any())
        .collect();
    assert_eq!(names, ["done"]);
}

/// A run reads its claim and creates its Job a few API calls later. The grace
/// period covers that gap, so the Job check sees every run that read the claim
/// before it was retired.
#[test]
fn a_retired_claim_is_kept_for_the_grace_period() {
    assert!(!grace_elapsed(1_000, 1_000));
    assert!(!grace_elapsed(1_000, 1_000 + RETIRE_GRACE_SECS - 1));
    assert!(grace_elapsed(1_000, 1_000 + RETIRE_GRACE_SECS));
    let meta = |annotations: serde_json::Value| -> kube::core::ObjectMeta {
        serde_json::from_value(serde_json::json!({ "annotations": annotations })).expect("meta")
    };
    assert_eq!(
        retired_at(&meta(serde_json::json!({
            crate::io::CACHE_RETIRED_ANNOTATION: "1970-01-01T00:16:40Z"
        }))),
        Some(1_000)
    );
    assert_eq!(retired_at(&meta(serde_json::json!({}))), None);
    // A mark that is not a time is not a retirement time. The claim is still
    // retired (`io::is_retired`), and `retire_claim` stamps it again.
    assert_eq!(
        retired_at(&meta(serde_json::json!({
            crate::io::CACHE_RETIRED_ANNOTATION: "yes"
        }))),
        None
    );
}

/// A PVC that still exists but that no `pvcSelector` of the policy matches any
/// more gets no further runs, so its claim has no further use.
#[test]
fn a_source_counts_only_while_a_selector_of_the_policy_matches_it() {
    let source = |labels: serde_json::Value| -> PersistentVolumeClaim {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": { "name": "data-a", "namespace": "billing", "labels": labels },
        }))
        .expect("PVC")
    };
    let selecting = |selector: serde_json::Value| {
        policy(serde_json::json!({
            "repository": { "kind": "ClusterRepository", "name": "shared" },
            "sources": [ { "pvcSelector": selector } ],
        }))
    };
    let by_label = selecting(serde_json::json!({
        "labelSelector": { "matchLabels": { "backup": "yes" } }
    }));
    assert!(policy_selects(
        &by_label,
        &source(serde_json::json!({ "backup": "yes" }))
    ));
    // The label was removed from the PVC, or the selector was changed.
    assert!(!policy_selects(&by_label, &source(serde_json::json!({}))));
    assert!(!policy_selects(
        &by_label,
        &source(serde_json::json!({ "backup": "no" }))
    ));
    // A selector with no labelSelector takes every PVC of the namespace.
    assert!(policy_selects(
        &selecting(serde_json::json!({})),
        &source(serde_json::json!({}))
    ));
    // The policy now names one PVC and has no selector at all.
    assert!(!policy_selects(
        &persistent_policy(),
        &source(serde_json::json!({ "backup": "yes" }))
    ));
}
