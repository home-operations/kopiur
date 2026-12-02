//! Waiting on the session pod: the missing-Secret verdicts and which pod is
//! the session.

use super::*;

fn waiting_pod(reason: &str, message: &str) -> Pod {
    serde_json::from_value(serde_json::json!({
        "metadata": { "name": "kopiur-browse-nas-0123abcd-x7k2p" },
        "status": {
            "phase": "Pending",
            "containerStatuses": [{
                "name": "mover",
                "image": "mover",
                "imageID": "",
                "ready": false,
                "restartCount": 0,
                "state": { "waiting": { "reason": reason, "message": message } }
            }]
        }
    }))
    .expect("pod fixture")
}

#[test]
fn a_pod_waiting_on_a_missing_secret_names_it() {
    let pod = waiting_pod(
        "CreateContainerConfigError",
        "secret \"kopiur-browse-nas-0123abcd-creds-0\" not found",
    );
    assert_eq!(
        missing_secret(&pod).as_deref(),
        Some("kopiur-browse-nas-0123abcd-creds-0")
    );
    assert_eq!(
        missing_secret(&waiting_pod("ContainerCreating", "")),
        None,
        "an ordinary start is not stuck"
    );
    assert_eq!(
        missing_secret(&waiting_pod(
            "CreateContainerConfigError",
            "configmap \"x\" not found"
        )),
        None
    );
}

#[test]
fn a_missing_copy_waits_out_the_operators_retry_unless_it_refused() {
    let job = "kopiur-browse-nas-0123abcd";
    let copy = format!("{job}-creds-0");
    let long = Duration::from_secs(120);
    assert!(
        stuck_verdict(job, "vaultwarden", &copy, None, true, long).is_none(),
        "a copy not written yet may be a retry away: keep waiting"
    );
    let refused = stuck_verdict(
        job,
        "vaultwarden",
        &copy,
        Some("namespace vaultwarden is not in allowedNamespaces. Fix: add it there"),
        true,
        Duration::from_secs(2),
    )
    .expect("a refusal ends the wait at once");
    assert!(
        matches!(&refused, OpsError::SessionCredsRefused { .. }),
        "{refused}"
    );
    assert!(
        refused.to_string().contains("Fix: add it there"),
        "{refused}"
    );
}

#[test]
fn only_a_live_pod_of_this_very_job_is_the_session() {
    // A session Job's name is reused, so the previous session's pod may
    // still be terminating under the same job-name label, with credentials
    // this session was never given. It is not this session.
    let pod = |owner_uid: &str, deleting: bool| -> Pod {
        let mut v = serde_json::json!({
            "metadata": {
                "name": "kopiur-browse-nas-0123abcd-x7k2p",
                "ownerReferences": [{
                    "apiVersion": "batch/v1", "kind": "Job",
                    "name": "kopiur-browse-nas-0123abcd", "uid": owner_uid,
                    "controller": true
                }]
            }
        });
        if deleting {
            v["metadata"]["deletionTimestamp"] = "2026-10-11T12:00:00Z".into();
        }
        serde_json::from_value(v).expect("pod fixture")
    };
    assert!(is_session_pod(&pod("this-uid", false), "this-uid"));
    assert!(!is_session_pod(&pod("previous-uid", false), "this-uid"));
    assert!(!is_session_pod(&pod("this-uid", true), "this-uid"));
}

#[test]
fn a_reused_session_trusts_a_refusal_only_once_the_operator_could_recheck_it() {
    let job = "kopiur-browse-nas-0123abcd";
    let copy = format!("{job}-creds-0");
    let refusal = Some("not allowed. Fix: allow it");
    // A session this call created: any refusal on it is about it.
    assert!(stuck_verdict(job, "ns", &copy, refusal, true, Duration::from_secs(1)).is_some());
    // A reused one may carry a refusal from before the gate was fixed.
    assert!(stuck_verdict(job, "ns", &copy, refusal, false, Duration::from_secs(1)).is_none());
    assert!(
        stuck_verdict(job, "ns", &copy, refusal, false, Duration::from_secs(25)).is_some(),
        "past the operator's re-check, a refusal still there is current"
    );
}

#[test]
fn a_missing_secret_of_the_namespace_itself_ends_the_wait_after_the_grace() {
    let job = "kopiur-browse-nas-0123abcd";
    assert!(stuck_verdict(job, "media", "creds", None, true, Duration::from_secs(5)).is_none());
    assert!(matches!(
        stuck_verdict(job, "media", "creds", None, true, Duration::from_secs(31)),
        Some(OpsError::SessionCredsMissing {
            projected: false,
            ..
        })
    ));
}

#[test]
fn a_missing_copy_points_at_the_operator_and_a_missing_secret_at_the_namespace() {
    let job = "kopiur-browse-nas-0123abcd";
    let copy = stuck_on_secret(job, "vaultwarden", &format!("{job}-creds-0")).to_string();
    assert!(
        copy.contains("features.credentialProjection.enabled"),
        "{copy}"
    );
    let own = stuck_on_secret(job, "vaultwarden", "creds").to_string();
    assert!(own.contains("create it in vaultwarden"), "{own}");
}
