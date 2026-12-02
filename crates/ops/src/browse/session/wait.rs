//! Waiting on the session pod: readiness (with the stuck-on-a-missing-Secret
//! verdict) and a replaced Job's disappearance.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::{Api, ListParams, LogParams};

use kopiur_api::consts::SESSION_CREDS_REFUSED_ANNOTATION;

use super::SessionProgress;
use crate::error::{OpsError, classify_kube};

/// The upstream label the Job controller stamps on its pods.
pub(super) const JOB_NAME_LABEL: &str = "batch.kubernetes.io/job-name";
/// How long `ensure` waits for the session pod to become Ready. Covers image
/// pull + scheduling + a cold object-store connect; the pod's own probe budget
/// (2s × 60) sits inside this.
pub(super) const READY_WAIT: Duration = Duration::from_secs(300);
/// Poll until the session Job's pod reports Ready (the mover wrote its
/// readiness marker after the read-only connect), reporting each poll through
/// `progress`. On pod failure, surfaces the pod's log tail.
pub(super) async fn wait_pod_ready(
    client: &kube::Client,
    namespace: &str,
    job_name: &str,
    created: bool,
    progress: &dyn SessionProgress,
) -> Result<String, OpsError> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let jobs: Api<Job> = Api::namespaced(client.clone(), namespace);
    let selector = format!("{JOB_NAME_LABEL}={job_name}");
    let started = std::time::Instant::now();
    let deadline = started + READY_WAIT;
    // The Secret the pod was last seen waiting on, so a deadline reached while
    // waiting on the operator's copy says so rather than "timed out".
    let mut stuck_on: Option<String> = None;
    progress.waiting(job_name);
    let result = loop {
        if std::time::Instant::now() > deadline {
            break Err(match stuck_on.as_deref() {
                Some(secret) => stuck_on_secret(job_name, namespace, secret),
                None => OpsError::SessionNotReady {
                    job: job_name.to_string(),
                    after: format!("{}s", READY_WAIT.as_secs()),
                },
            });
        }
        // The Job itself, each round: its uid picks out this session's pods,
        // and the operator records a refusal on it. A failed read is neither:
        // no pod matches, and the deadline still ends the wait.
        let job = jobs.get_opt(job_name).await.ok().flatten();
        let uid = job.as_ref().and_then(|j| j.uid()).unwrap_or_default();
        let refusal = job.as_ref().and_then(|j| {
            j.annotations()
                .get(SESSION_CREDS_REFUSED_ANNOTATION)
                .cloned()
        });
        let list = pods
            .list(&ListParams::default().labels(&selector))
            .await
            .map_err(|e| classify_kube("list", "Pod", "pods", Some(namespace), None, e));
        let list: Vec<Pod> = match list {
            Ok(l) => l
                .items
                .into_iter()
                .filter(|p| is_session_pod(p, &uid))
                .collect(),
            Err(e) => break Err(e),
        };
        if let Some(pod) = list.iter().find(|p| pod_is_ready(p)) {
            break Ok(pod.name_any());
        }
        if let Some(secret) = list.iter().find_map(missing_secret) {
            if let Some(stop) = stuck_verdict(
                job_name,
                namespace,
                &secret,
                refusal.as_deref(),
                created,
                started.elapsed(),
            ) {
                break Err(stop);
            }
            stuck_on = Some(secret);
        }
        if let Some(failed) = list.iter().find(|p| pod_phase(p) == Some("Failed")) {
            let tail = pod_log_tail(&pods, &failed.name_any()).await;
            break Err(OpsError::SessionPodFailed {
                job: job_name.to_string(),
                namespace: namespace.to_string(),
                detail: tail,
            });
        }
        progress.waiting_tick();
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    progress.waiting_done();
    result
}

/// How long a session pod may wait on a missing Secret of its own namespace
/// before the wait gives up on it: nothing will create that one but a person.
/// A missing *copy* is waited out for the whole readiness budget instead, since
/// the operator may be a retry away from writing it, unless it has said it
/// will not ([`stuck_verdict`]).
pub(super) const MISSING_SECRET_GRACE: Duration = Duration::from_secs(30);

/// The credential Secret a pod is waiting for, when the kubelet cannot start it
/// because that Secret does not exist (`CreateContainerConfigError`,
/// `secret "<name>" not found`). Pure.
pub(super) fn missing_secret(pod: &Pod) -> Option<String> {
    pod.status
        .as_ref()
        .and_then(|s| s.container_statuses.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|c| c.state.as_ref()?.waiting.as_ref())
        .filter(|w| w.reason.as_deref() == Some("CreateContainerConfigError"))
        .find_map(|w| {
            let message = w.message.as_deref()?;
            let rest = message.strip_prefix("secret \"")?;
            let (name, tail) = rest.split_once('"')?;
            tail.trim_start()
                .starts_with("not found")
                .then(|| name.to_string())
        })
}

/// How long a refusal found on a reused session may be stale: the operator's
/// re-check interval, plus a little for the write to land.
pub(super) const STALE_REFUSAL: Duration =
    Duration::from_secs(kopiur_api::consts::SESSION_CREDS_RECHECK_SECS + 5);

/// **Pure.** Whether `pod` belongs to this session: owned by the Job with
/// `job_uid`, and not on its way out. A session Job's name is reused, so the
/// previous session's pod can still be terminating under the same `job-name`
/// label, holding credentials this session was never given.
pub(super) fn is_session_pod(pod: &Pod, job_uid: &str) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .owner_references()
            .iter()
            .any(|o| o.kind == "Job" && o.uid == job_uid)
}

/// **Pure.** Whether a session pod stuck on `secret` after `waited` should end
/// the wait, and with what. A missing copy (`{job}-creds-*`) ends it only when
/// the operator recorded a refusal on the Job; otherwise the operator may still
/// write it, and the wait goes on. A missing Secret of the namespace itself ends
/// it after [`MISSING_SECRET_GRACE`].
///
/// A refusal on a session this call `created` is about it. One on a reused
/// session may predate a gate someone just fixed, so it is trusted only once
/// the operator has had its re-check ([`STALE_REFUSAL`]) and still says so.
pub(super) fn stuck_verdict(
    job: &str,
    namespace: &str,
    secret: &str,
    refusal: Option<&str>,
    created: bool,
    waited: Duration,
) -> Option<OpsError> {
    let projected = secret.starts_with(&format!("{job}-creds-"));
    let refusal = refusal.filter(|_| created || waited > STALE_REFUSAL);
    match (projected, refusal) {
        (true, Some(reason)) => Some(OpsError::SessionCredsRefused {
            job: job.to_string(),
            reason: reason.to_string(),
        }),
        (true, None) => None,
        (false, _) => {
            (waited > MISSING_SECRET_GRACE).then(|| stuck_on_secret(job, namespace, secret))
        }
    }
}

/// The error for a session pod stuck on `secret`: the operator's missing copy,
/// or a Secret of the session's own namespace that is not there. Pure.
pub(super) fn stuck_on_secret(job: &str, namespace: &str, secret: &str) -> OpsError {
    OpsError::SessionCredsMissing {
        job: job.to_string(),
        namespace: namespace.to_string(),
        secret: secret.to_string(),
        projected: secret.starts_with(&format!("{job}-creds-")),
    }
}

/// Whether a pod's `Ready` condition is `True`. Pure.
pub(super) fn pod_is_ready(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|conds| {
            conds
                .iter()
                .any(|c| c.type_ == "Ready" && c.status == "True")
        })
}

/// A pod's phase string, if reported.
pub(super) fn pod_phase(pod: &Pod) -> Option<&str> {
    pod.status.as_ref().and_then(|s| s.phase.as_deref())
}

/// Best-effort tail of a failed session pod's logs for the error message.
pub(super) async fn pod_log_tail(pods: &Api<Pod>, pod: &str) -> String {
    match pods
        .logs(
            pod,
            &LogParams {
                tail_lines: Some(15),
                ..Default::default()
            },
        )
        .await
    {
        Ok(text) if !text.trim().is_empty() => text.trim_end().to_string(),
        _ => "(no pod logs available)".to_string(),
    }
}

/// Poll until a Job is fully gone (its replacement can then be created under
/// the same deterministic name).
pub(super) async fn wait_job_gone(jobs_api: &Api<Job>, name: &str) -> Result<(), OpsError> {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        match jobs_api.get_opt(name).await {
            Ok(None) => return Ok(()),
            Ok(Some(_)) if std::time::Instant::now() > deadline => {
                return Err(OpsError::SessionNotReady {
                    job: name.to_string(),
                    after: "60s (deleting the previous, expired session)".to_string(),
                });
            }
            Ok(Some(_)) => tokio::time::sleep(Duration::from_millis(500)).await,
            Err(e) => {
                return Err(classify_kube("get", "Job", "jobs", None, Some(name), e));
            }
        }
    }
}
