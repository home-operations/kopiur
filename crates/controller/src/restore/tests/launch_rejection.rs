//! #887 review: a rejection inside the restore mover launch is reported by
//! WHICH object was refused — only the Job may be told to use a shorter name.

use super::*;

fn rejected(kind: &str) -> Error {
    io::child_apply_error(
        kind,
        "media",
        "obj",
        kopiur_testkit::api_error(
            422,
            "Invalid",
            "roleRef: Invalid value: cannot change roleRef",
        ),
    )
}

#[test]
fn each_launch_object_kind_maps_to_its_own_rejection() {
    for (kind, want) in [
        ("Job", RejectedLaunchObject::MoverJob),
        ("RoleBinding", RejectedLaunchObject::MoverIdentity),
        ("Role", RejectedLaunchObject::MoverIdentity),
        ("ServiceAccount", RejectedLaunchObject::MoverIdentity),
        ("Secret", RejectedLaunchObject::MoverInputs),
        ("ConfigMap", RejectedLaunchObject::MoverInputs),
        ("PersistentVolumeClaim", RejectedLaunchObject::CacheClaim),
        ("Deployment", RejectedLaunchObject::Other),
    ] {
        assert_eq!(RejectedLaunchObject::of_kind(kind), want, "{kind}");
    }
}

#[test]
fn only_a_rejected_job_is_reported_as_mover_job_rejected_with_a_name_fix() {
    let job = RejectedLaunchObject::MoverJob;
    assert_eq!(job.reason(), crate::consts::MOVER_JOB_REJECTED_REASON);
    let msg = mover_job_rejected_message(job, &rejected("Job"));
    assert!(msg.contains("--name"), "{msg}");
    assert!(msg.contains("will not be retried"), "{msg}");

    let rb = RejectedLaunchObject::MoverIdentity;
    assert_eq!(rb.reason(), crate::consts::MOVER_LAUNCH_REJECTED_REASON);
    let msg = mover_job_rejected_message(rb, &rejected("RoleBinding"));
    assert!(
        !msg.contains("shorter"),
        "a RoleBinding is not fixed by a name: {msg}"
    );
    assert!(msg.contains("roleRef"), "{msg}");
    assert!(
        msg.contains("RoleBinding `media/obj`"),
        "names the refused object: {msg}"
    );
    for other in [
        RejectedLaunchObject::MoverInputs,
        RejectedLaunchObject::CacheClaim,
        RejectedLaunchObject::Other,
    ] {
        let msg = mover_job_rejected_message(other, &rejected("Secret"));
        assert!(!msg.contains("shorter"), "{other:?}: {msg}");
        assert!(msg.contains("Fix:"), "{other:?}: {msg}");
    }
}

#[test]
fn a_mover_launch_rejected_restore_is_never_retried() {
    let restore: Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "app", "namespace": "media", "uid": "u" },
        "spec": {
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "data" } },
        },
        "status": {
            "phase": "Failed",
            "retry": { "attempts": 0 },
            "failure": { "kopiaErrorClass": "RepositoryUnavailable", "message": "x",
                         "retryRecommended": true, "op": "repository connect" },
            "conditions": [{ "type": "Ready", "status": "False",
                "reason": crate::consts::MOVER_LAUNCH_REJECTED_REASON, "message": "m",
                "lastTransitionTime": "2026-12-01T00:00:00Z" }],
        },
    }))
    .expect("restore");
    assert_eq!(
        direct_retry_eligibility(&restore, chrono::Utc::now()),
        RetryEligibility::NotEligible
    );
}
