//! Waiting on the session pod: the missing-Secret verdicts and which pod is
//! the session.

use super::*;

use crate::error::MissingSessionSecret;

const COPY: MissingSessionSecret = MissingSessionSecret::OperatorCopy;
const OWN: MissingSessionSecret = MissingSessionSecret::InNamespace;
const JOB: &str = "kopiur-browse-nas-0123abcd";

/// [`stuck_verdict`] for session Job [`JOB`] in `media`, stuck on `secret`
/// after `waited_secs`.
fn verdict(
    secret: &str,
    missing: &MissingSessionSecret,
    refusal: Option<&str>,
    created: bool,
    waited_secs: u64,
) -> Option<OpsError> {
    stuck_verdict(
        JOB,
        "media",
        secret,
        missing,
        refusal,
        created,
        Duration::from_secs(waited_secs),
    )
}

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
    let job = JOB;
    let copy = format!("{job}-creds-0");
    assert!(
        verdict(&copy, &COPY, None, true, 120).is_none(),
        "a copy not written yet may be a retry away: keep waiting"
    );
    let refused = verdict(
        &copy,
        &COPY,
        Some("namespace vaultwarden is not in allowedNamespaces. Fix: add it there"),
        true,
        2,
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
    let job = JOB;
    let copy = format!("{job}-creds-0");
    let refusal = Some("not allowed. Fix: allow it");
    // A session this call created: any refusal on it is about it.
    assert!(verdict(&copy, &COPY, refusal, true, 1).is_some());
    // A reused one may carry a refusal from before the gate was fixed.
    assert!(verdict(&copy, &COPY, refusal, false, 1).is_none());
    assert!(
        verdict(&copy, &COPY, refusal, false, 25).is_some(),
        "past the operator's re-check, a refusal still there is current"
    );
}

#[test]
fn a_missing_secret_of_the_namespace_itself_ends_the_wait_after_the_grace() {
    let self_managed = MissingSessionSecret::SelfManaged {
        source_namespace: Some("kopiur".into()),
        execution: kopiur_api::ExecutionMode::InNamespace,
    };
    for missing in [OWN, self_managed] {
        assert!(verdict("creds", &missing, None, true, 5).is_none());
        // A refusal on the Job is about a copy, never about a Secret a person
        // creates: the grace still decides.
        assert!(verdict("creds", &missing, Some("refused. Fix: x"), true, 5).is_none());
        assert!(matches!(
            verdict("creds", &missing, None, true, 31),
            Some(OpsError::SessionCredsMissing { missing: m, .. }) if m == missing
        ));
    }
}

#[test]
fn a_missing_secret_is_classified_from_the_name_and_the_plan() {
    let job = JOB;
    let plan = [
        SessionCreds::Direct("local".into()),
        SessionCreds::SelfManaged {
            name: "creds".into(),
            source_namespace: Some("kopiur".into()),
            execution: kopiur_api::ExecutionMode::InNamespace,
        },
    ];
    assert_eq!(missing_kind(job, &format!("{job}-creds-1"), &plan), COPY);
    assert_eq!(missing_kind(job, "local", &plan), OWN);
    assert_eq!(
        missing_kind(job, "creds", &plan),
        MissingSessionSecret::SelfManaged {
            source_namespace: Some("kopiur".into()),
            execution: kopiur_api::ExecutionMode::InNamespace,
        }
    );
    assert_eq!(missing_kind(job, "unknown", &plan), OWN);
    // Only this Job's `-creds-N` names are copies.
    assert_eq!(missing_kind(job, "other-job-creds-0", &plan), OWN);
    assert_eq!(missing_kind(job, &format!("{job}-other-0"), &plan), OWN);
    // This snapshot would have a copy made, but it joined a session another,
    // not opted-in, snapshot started, which loads the original's name.
    let projected = [SessionCreds::Projected {
        source_namespace: "kopiur".into(),
        source_name: "creds".into(),
        copy_name: format!("{job}-creds-0"),
    }];
    assert_eq!(
        missing_kind(job, "creds", &projected),
        MissingSessionSecret::JoinedSelfManaged {
            source_namespace: "kopiur".into()
        }
    );
    // And the other way round: a copy is a copy whatever the plan says.
    assert_eq!(missing_kind(job, &format!("{job}-creds-0"), &plan), COPY);
}

#[test]
fn a_missing_copy_points_at_the_operator_and_a_missing_secret_at_the_namespace() {
    let job = JOB;
    let copy = stuck_on_secret(job, "vaultwarden", &format!("{job}-creds-0"), &COPY).to_string();
    assert!(
        copy.contains("features.credentialProjection.enabled"),
        "{copy}"
    );
    let own = stuck_on_secret(job, "vaultwarden", "creds", &OWN).to_string();
    assert!(own.contains("create it in vaultwarden"), "{own}");
}

/// #893: the user's self-managed copy is missing from the session's namespace.
/// The message says which Secret to create where, and the alternative.
#[test]
fn a_missing_self_managed_secret_names_both_remedies() {
    let job = JOB;
    let msg = stuck_on_secret(
        job,
        "vaultwarden",
        "kopia-rustfs-creds",
        &MissingSessionSecret::SelfManaged {
            source_namespace: Some("kopiur".into()),
            execution: kopiur_api::ExecutionMode::InNamespace,
        },
    )
    .to_string();
    assert!(
        msg.contains("create Secret \"kopia-rustfs-creds\" in namespace vaultwarden"),
        "{msg}"
    );
    assert!(msg.contains("the one in namespace kopiur"), "{msg}");
    assert!(
        msg.contains("spec.credentialProjection.allowed: true"),
        "{msg}"
    );
    assert!(
        msg.contains("spec.credentialProjection.enabled: true"),
        "{msg}"
    );
    let unpinned = stuck_on_secret(
        job,
        "vaultwarden",
        "creds",
        &MissingSessionSecret::SelfManaged {
            source_namespace: None,
            execution: kopiur_api::ExecutionMode::InNamespace,
        },
    )
    .to_string();
    assert!(
        unpinned.contains("the repository credentials"),
        "{unpinned}"
    );
}

/// An opted-in snapshot that joined a self-managed session another snapshot
/// started: enabling projection and taking a new snapshot would not help it
/// (its run already opted in). The two real ways out are creating the Secret
/// or ending that session so a session with the operator's copy is started.
#[test]
fn an_opted_in_snapshot_in_a_self_managed_session_is_told_to_end_it_or_create_the_secret() {
    let joined = MissingSessionSecret::JoinedSelfManaged {
        source_namespace: "kopiur".into(),
    };
    assert!(verdict("creds", &joined, None, false, 5).is_none());
    let msg = verdict("creds", &joined, None, false, 31)
        .expect("a Secret only a person creates ends the wait after the grace")
        .to_string();
    assert!(
        msg.contains("Create Secret \"creds\" in namespace media"),
        "{msg}"
    );
    assert!(msg.contains("the one in namespace kopiur"), "{msg}");
    assert!(msg.contains("kubectl kopiur session end"), "{msg}");
    assert!(msg.contains("session with the operator's copy"), "{msg}");
    assert!(
        !msg.contains("browse a snapshot taken after that"),
        "this run already opted in, so a newer snapshot is not the fix: {msg}"
    );
}

/// #893 final review: under `execution.mode: Central` nothing is ever copied,
/// so the fix for a missing self-managed Secret is to create it in the
/// operator namespace. Offering "enable credentialProjection" would send the
/// user to change two specs for nothing.
#[test]
fn a_missing_self_managed_secret_under_central_offers_only_the_fix_that_applies() {
    let msg = stuck_on_secret(
        JOB,
        "kopiur-system",
        "kopia-rustfs-creds",
        &MissingSessionSecret::SelfManaged {
            source_namespace: Some("secrets".into()),
            execution: kopiur_api::ExecutionMode::Central,
        },
    )
    .to_string();
    assert!(
        msg.contains("create Secret \"kopia-rustfs-creds\" in namespace kopiur-system"),
        "{msg}"
    );
    assert!(msg.contains("the operator namespace"), "{msg}");
    assert!(msg.contains("the one in namespace secrets"), "{msg}");
    assert!(msg.contains("execution.mode: Central"), "{msg}");
    assert!(
        !msg.contains("credentialProjection.allowed: true")
            && !msg.contains("credentialProjection.enabled: true"),
        "projection is not a fix under Central: {msg}"
    );
    assert!(msg.contains("credentialProjection does not apply"), "{msg}");
}

/// The execution mode reaches the message through the session's plan.
#[test]
fn the_missing_kind_carries_the_plans_execution_mode() {
    let plan = [SessionCreds::SelfManaged {
        name: "creds".into(),
        source_namespace: Some("secrets".into()),
        execution: kopiur_api::ExecutionMode::Central,
    }];
    assert_eq!(
        missing_kind(JOB, "creds", &plan),
        MissingSessionSecret::SelfManaged {
            source_namespace: Some("secrets".into()),
            execution: kopiur_api::ExecutionMode::Central,
        }
    );
}
