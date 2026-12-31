use super::*;

// --- #813: a direct restore retries after a repository outage ----------------

fn direct_restore(spec_extra: serde_json::Value, status: serde_json::Value) -> Restore {
    let mut spec = serde_json::json!({
        "source": { "snapshotRef": { "name": "b" } },
        "target": { "pvcRef": { "name": "data" } },
    });
    if let (Some(spec), Some(extra)) = (spec.as_object_mut(), spec_extra.as_object()) {
        for (k, v) in extra {
            spec.insert(k.clone(), v.clone());
        }
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "app", "namespace": "media", "uid": "uid-r" },
        "spec": spec,
        "status": status,
    }))
    .expect("a Restore decodes the cluster's way")
}

fn outage_failure_json() -> serde_json::Value {
    serde_json::json!({
        "kopiaErrorClass": "RepositoryUnavailable",
        "message": "connection refused",
        "retryRecommended": true,
        "op": "repository connect",
    })
}

#[test]
fn a_failed_direct_restore_is_looked_at_again_only_when_armed_and_out_by_an_outage() {
    let now = at("2026-12-01T00:00:00Z");
    let eligible = |spec: serde_json::Value, status: serde_json::Value| {
        direct_retry_eligibility(&direct_restore(spec, status), now)
    };
    let none = || serde_json::json!({});
    let armed = serde_json::json!({ "attempts": 0 });

    // The case: launched by this build, failed at connect.
    assert_eq!(
        eligible(
            none(),
            serde_json::json!({ "phase": "Failed", "retry": armed, "failure": outage_failure_json() })
        ),
        RetryEligibility::Eligible
    );

    // NOT armed: it failed before the upgrade. Its target PVC may hold newer
    // data by now, so it is never re-run on its own.
    assert_eq!(
        eligible(
            none(),
            serde_json::json!({ "phase": "Failed", "failure": outage_failure_json() })
        ),
        RetryEligibility::NotEligible
    );
    // Armed, but the mover reported nothing, or something that is not an outage.
    assert_eq!(
        eligible(
            none(),
            serde_json::json!({ "phase": "Failed", "retry": armed })
        ),
        RetryEligibility::NotEligible
    );
    let mut auth = outage_failure_json();
    auth["kopiaErrorClass"] = "AuthFailure".into();
    assert_eq!(
        eligible(
            none(),
            serde_json::json!({ "phase": "Failed", "retry": armed, "failure": auth })
        ),
        RetryEligibility::NotEligible
    );
    // Any phase but Failed is not this function's business.
    for phase in [
        "Pending",
        "Resolving",
        "Restoring",
        "Completed",
        "SomethingNewer",
    ] {
        assert_eq!(
            eligible(
                none(),
                serde_json::json!({ "phase": phase, "retry": armed, "failure": outage_failure_json() })
            ),
            RetryEligibility::NotEligible,
            "{phase}"
        );
    }
    // A failure this operator already declared final for another reason. Both
    // can carry a stale outage block; neither is re-run.
    for reason in ["MoverPodWedged", "RepositoryRetriesExhausted"] {
        let status = serde_json::json!({
            "phase": "Failed", "retry": armed, "failure": outage_failure_json(),
            "conditions": [{
                "type": "Ready", "status": "False", "reason": reason, "message": "m",
                "lastTransitionTime": "2026-12-01T00:00:00Z"
            }]
        });
        assert_eq!(
            eligible(none(), status),
            RetryEligibility::NotEligible,
            "{reason}"
        );
    }
    // Retries turned off, or used up.
    let failed = || serde_json::json!({ "phase": "Failed", "retry": { "attempts": 2 }, "failure": outage_failure_json() });
    assert_eq!(
        eligible(
            serde_json::json!({ "policy": { "onRepositoryUnavailable": "Fail" } }),
            failed()
        ),
        RetryEligibility::NotEligible
    );
    // The failure that uses up the last attempt still goes to the driver: it
    // is the driver that records `RepositoryRetriesExhausted` (and that reason,
    // tested above, is what then keeps the restore out for good). Falling
    // through here would leave it labelled a plain `MoverJobFailed`.
    assert_eq!(
        eligible(
            serde_json::json!({ "policy": { "repositoryRetry": { "maxAttempts": 3 } } }),
            failed()
        ),
        RetryEligibility::Eligible,
        "the third failure reaches maxAttempts: 3, and the driver must record that"
    );
    assert_eq!(
        eligible(
            serde_json::json!({ "policy": { "repositoryRetry": { "maxAttempts": 4 } } }),
            failed()
        ),
        RetryEligibility::Eligible
    );
}

/// A stream target is never fed twice, and a user's PVC under options that
/// keep existing files is never re-run once a pod may have written. The guard
/// is optimistic (it assumes one pod); the driver decides against the live
/// Job, and this is that decision.
#[test]
fn a_direct_target_that_may_be_dirty_and_cannot_be_rerun_is_final() {
    use kopiur_mover::error::KopiaOp;
    let block = outage_block(KopiaOp::RepositoryConnect);
    let decide = |restore: &Restore, pod_attempts: Option<i32>| {
        mover_failure_disposition(
            ObservedFailure {
                failure: Some(&block),
                job_uid: Some("job-1"),
                pod_attempts,
            },
            direct_dirty_target(&restore.spec.target, restore.spec.options.as_ref()),
            kopiur_api::repository_outage_policy(restore.spec.policy.as_ref()),
            None,
            at("2026-12-01T00:00:00Z"),
        )
    };
    let is_retry = |d: MoverFailureDisposition| matches!(d, MoverFailureDisposition::Retry { .. });

    let keep_existing = direct_restore(
        serde_json::json!({ "options": { "skipExisting": true } }),
        serde_json::json!({}),
    );
    // One pod, failed at connect: nothing was written, so even this is safe.
    assert!(is_retry(decide(&keep_existing, Some(1))));
    // Three pods: a later one may have written and died. Final.
    assert_eq!(
        decide(&keep_existing, Some(3)),
        MoverFailureDisposition::Terminal
    );

    let stream = direct_restore(
        serde_json::json!({ "target": { "streamExec": {
            "fileName": "dump.sql",
            "workloadExec": { "podSelector": { "matchLabels": { "app": "db" } }, "command": ["psql"] }
        } } }),
        serde_json::json!({}),
    );
    assert!(is_retry(decide(&stream, Some(1))));
    assert_eq!(decide(&stream, Some(2)), MoverFailureDisposition::Terminal);

    // The default (overwrite) into a PVC re-runs safely either way.
    let plain = direct_restore(serde_json::json!({}), serde_json::json!({}));
    assert!(is_retry(decide(&plain, Some(3))));
}

#[test]
fn a_direct_restore_is_armed_once_at_launch_and_cleared_on_success() {
    // First launch: armed.
    let fresh = direct_restore(
        serde_json::json!({}),
        serde_json::json!({ "phase": "Pending" }),
    );
    let mut status = serde_json::json!({ "phase": "Restoring" });
    arm_direct_retry(&mut status, &fresh);
    assert_eq!(status["retry"], serde_json::json!({ "attempts": 0 }));

    // A relaunch after a counted failure keeps its count (and so its backoff).
    let retried = direct_restore(
        serde_json::json!({}),
        serde_json::json!({ "phase": "Pending", "retry": { "attempts": 3 } }),
    );
    let mut status = serde_json::json!({ "phase": "Restoring" });
    arm_direct_retry(&mut status, &retried);
    assert!(status.get("retry").is_none(), "{status}");

    // Success clears the record, whichever path writes it.
    let done = restore_success_status(&retried, None, None);
    assert_eq!(done["retry"], serde_json::Value::Null, "{done}");
    assert_eq!(done["phase"], "Completed");
}

/// A restore waiting to retry is `Pending`, so everything that already keys on
/// "not launched yet" applies to it unchanged: the repository gate holds it
/// behind a not-Ready repository, it is not terminal at the guard, and its
/// projected credentials are worth reclaiming meanwhile.
#[test]
fn a_direct_restore_waiting_to_retry_is_treated_as_not_yet_launched() {
    let waiting = direct_restore(
        serde_json::json!({}),
        serde_json::json!({
            "phase": "Pending",
            "retry": { "attempts": 1, "nextAttemptAt": "2026-12-01T00:00:30Z" }
        }),
    );
    let phase = waiting.status.as_ref().and_then(|s| s.phase.as_ref());
    assert!(restore_awaiting_launch(phase));
    assert!(!phase_is_terminal_at_guard(
        phase.unwrap(),
        PopulatorState::DirectTarget
    ));
    assert!(plan::creds_reap_worth_trying(&waiting));
    assert_eq!(
        direct_retry_eligibility(&waiting, at("2026-12-01T00:00:00Z")),
        RetryEligibility::NotEligible,
        "nothing to decide until it fails again"
    );
    assert_eq!(
        retry_wait(
            waiting.status.as_ref().and_then(|s| s.retry.as_ref()),
            at("2026-12-01T00:00:10Z")
        ),
        Some(std::time::Duration::from_secs(20))
    );
}
