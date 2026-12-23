//! #887 final review: only a rejection of the restore mover Job ITSELF that
//! carries field-validation causes is final. An admission-policy denial (no
//! causes) and a rejected launch object are left to the structural retry.

use super::*;

fn rejected(kind: &str, fields: &[&str]) -> Error {
    io::child_apply_error(
        kind,
        "media",
        "obj",
        kopiur_testkit::invalid_error(
            "metadata.labels: must be no more than 63 characters",
            fields,
        ),
    )
}

#[test]
fn only_a_job_rejected_for_its_own_fields_is_final() {
    let field = ["metadata.labels"];
    for (err, final_, why) in [
        (
            rejected("Job", &field),
            true,
            "the Job, with field causes (#887)",
        ),
        (
            rejected("Job", &[]),
            false,
            "the Job, cause-less: an admission policy",
        ),
        (
            rejected("RoleBinding", &field),
            false,
            "an immutable roleRef",
        ),
        (rejected("Secret", &field), false, "a launch input"),
        (
            rejected("PersistentVolumeClaim", &field),
            false,
            "the cache claim",
        ),
        (rejected("Deployment", &field), false, "any other kind"),
        (
            Error::Kube(kopiur_testkit::api_error(403, "Forbidden", "no")),
            false,
            "not a rejection at all",
        ),
        (
            Error::Invariant("x".into()),
            false,
            "not an apiserver answer",
        ),
    ] {
        assert_eq!(
            restore_job_rejection_is_final(&err),
            final_,
            "{why}: {err:?}"
        );
    }
}

#[test]
fn the_final_rejection_message_says_what_why_and_fix() {
    let msg = mover_job_rejected_message(&rejected("Job", &["metadata.labels"]));
    assert!(msg.contains("will not be retried"), "{msg}");
    assert!(
        msg.contains("Job `media/obj`"),
        "names the refused Job: {msg}"
    );
    assert!(
        msg.contains("63 characters"),
        "keeps the apiserver's words: {msg}"
    );
    assert!(msg.contains("--name"), "{msg}");
}

/// `MoverLaunchRejected` is a non-terminal `Stalled` reason now, never a
/// `Ready` reason on a `Failed` Restore, so it no longer blocks a retry of a
/// Restore that failed for a repository outage.
#[test]
fn only_mover_job_rejected_is_a_final_ready_reason() {
    let restore_with = |reason: &str| -> Restore {
        serde_json::from_value(serde_json::json!({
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
                    "reason": reason, "message": "m",
                    "lastTransitionTime": "2026-12-01T00:00:00Z" }],
            },
        }))
        .expect("restore")
    };
    assert_eq!(
        direct_retry_eligibility(
            &restore_with(crate::consts::MOVER_JOB_REJECTED_REASON),
            chrono::Utc::now()
        ),
        RetryEligibility::NotEligible
    );
    assert_ne!(
        direct_retry_eligibility(
            &restore_with(crate::consts::MOVER_JOB_FAILED_REASON),
            chrono::Utc::now()
        ),
        RetryEligibility::NotEligible,
        "an ordinary outage failure is still retried"
    );
}
