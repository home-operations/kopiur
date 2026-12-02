use super::*;

// --- #812: reclaiming the Restore's projected credential copy ----------------

fn owned_job(owner_uid: &str, terminal: Option<&str>) -> k8s_openapi::api::batch::v1::Job {
    use k8s_openapi::api::batch::v1::{Job, JobCondition, JobStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
    Job {
        metadata: kube::core::ObjectMeta {
            owner_references: Some(vec![OwnerReference {
                api_version: "kopiur.home-operations.com/v1alpha1".into(),
                kind: "Restore".into(),
                name: "app".into(),
                uid: owner_uid.into(),
                controller: Some(true),
                block_owner_deletion: None,
            }]),
            ..Default::default()
        },
        status: Some(JobStatus {
            conditions: terminal.map(|type_| {
                vec![JobCondition {
                    type_: type_.into(),
                    status: "True".into(),
                    ..Default::default()
                }]
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn the_creds_reap_waits_for_every_job_the_restore_owns() {
    // No Jobs at all: nothing can load the copy.
    assert!(plan::restore_jobs_all_finished(&[], "uid-r"));
    // Finished either way counts: a Failed Job starts no more pods.
    let done = [
        owned_job("uid-r", Some("Complete")),
        owned_job("uid-r", Some("Failed")),
    ];
    assert!(plan::restore_jobs_all_finished(&done, "uid-r"));
    // One claim still populating holds the copy for all of them: every claim of
    // a Restore shares the one `<restore>-restore-creds-N` copy.
    let mixed = [
        owned_job("uid-r", Some("Complete")),
        owned_job("uid-r", None),
    ];
    assert!(!plan::restore_jobs_all_finished(&mixed, "uid-r"));
    // Another CR's running Job loads that CR's copy, not this one.
    let foreign = [owned_job("uid-other", None)];
    assert!(plan::restore_jobs_all_finished(&foreign, "uid-r"));
    // An owner that is not the controller does not make the Job ours.
    let mut not_controller = owned_job("uid-r", None);
    not_controller.metadata.owner_references.as_mut().unwrap()[0].controller = Some(false);
    assert!(plan::restore_jobs_all_finished(&[not_controller], "uid-r"));
}

fn restore_for_reap(target: serde_json::Value, status: serde_json::Value) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "app", "namespace": "media", "uid": "uid-r" },
        "spec": { "source": { "snapshotRef": { "name": "b" } }, "target": target },
        "status": status,
    }))
    .expect("a Restore decodes the cluster's way")
}

#[test]
fn the_creds_reap_stamp_is_read_from_status_cleanup() {
    let stamped = restore_for_reap(
        serde_json::json!({ "pvcRef": { "name": "data" } }),
        serde_json::json!({ "cleanup": { "credsReapedAt": "2026-12-01T00:00:00Z" } }),
    );
    assert!(plan::creds_reaped(stamped.status.as_ref()));
    // The launch clears the stamp to an empty `cleanup`, which is NOT reaped.
    let cleared = restore_for_reap(
        serde_json::json!({ "pvcRef": { "name": "data" } }),
        serde_json::json!({ "cleanup": {} }),
    );
    assert!(!plan::creds_reaped(cleared.status.as_ref()));
    assert!(!plan::creds_reaped(None));
}

#[test]
fn a_reap_is_attempted_only_when_the_status_shows_no_mover_in_flight() {
    let direct = |phase: &str| {
        restore_for_reap(
            serde_json::json!({ "pvcRef": { "name": "data" } }),
            serde_json::json!({ "phase": phase }),
        )
    };
    for (phase, worth) in [
        ("Restoring", false),
        ("Completed", true),
        ("Failed", true),
        // Waiting to retry after a repository outage: no Job, so the copy
        // should not sit in the namespace for the whole outage.
        ("Pending", true),
        ("Resolving", true),
    ] {
        assert_eq!(
            plan::creds_reap_worth_trying(&direct(phase)),
            worth,
            "{phase}"
        );
    }
    let populator = |phases: &[&str]| {
        let claims: serde_json::Map<String, serde_json::Value> = phases
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("pvc-{i}"), serde_json::json!({ "phase": p })))
            .collect();
        restore_for_reap(
            serde_json::json!({ "populator": {} }),
            serde_json::json!({ "claims": claims }),
        )
    };
    assert!(plan::creds_reap_worth_trying(&populator(&[])));
    assert!(plan::creds_reap_worth_trying(&populator(&[
        "Populated",
        "Failed",
        "Pending"
    ])));
    assert!(!plan::creds_reap_worth_trying(&populator(&[
        "Populated",
        "Populating"
    ])));
    assert!(!plan::creds_reap_worth_trying(&populator(&["Rebinding"])));
}
