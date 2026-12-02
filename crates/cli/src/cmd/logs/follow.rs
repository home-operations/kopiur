//! Following a mover Job's logs in the background while a just-created
//! Snapshot/Restore runs (`snapshot now --logs` / `restore --logs`).

use k8s_openapi::api::core::v1::Pod;
use kopiur_api::{Restore, Snapshot};
use kube::ResourceExt;
use kube::api::{Api, ListParams, LogParams};

use super::{
    JOB_NAME_LABEL, JobAt, LogsTarget, newest_pod, newest_restore_job, recorded_job, stream_pod,
};
use crate::context::KubeCtx;

/// Is it certain no further per-Snapshot mover pod can appear? `true` means
/// `logs -f` can stop following.
///
/// Deliberately NOT "is the work finished?" ([`SnapshotPhase::is_terminal`]):
/// `Deleting` is in-flight work there, but its deletion runs in a batched
/// per-repository `snapdel-*` Job, never a per-Snapshot mover pod, so following
/// a wedged finalizer would hang forever. Every other phase — including an
/// unrecognized one (keep following) — is the api's answer.
pub(super) fn snapshot_terminal(snap: &Snapshot) -> bool {
    use kopiur_api::SnapshotPhase;
    match snap.status.as_ref().and_then(|s| s.phase.as_ref()) {
        None => false,
        // No per-Snapshot mover pod: deletes are batched (ADR-0006).
        Some(SnapshotPhase::Deleting) => true,
        Some(p) => p.is_terminal(),
    }
}

/// Is the restore in a phase where no further mover pods can appear? The api's
/// [`kopiur_api::RestorePhase::is_terminal`]; no status yet is not terminal.
pub(super) fn restore_terminal(restore: &Restore) -> bool {
    restore
        .status
        .as_ref()
        .and_then(|s| s.phase.as_ref())
        .is_some_and(kopiur_api::RestorePhase::is_terminal)
}

/// One polling observation of the target CR for the background streamer:
/// gone / (terminal?, job name?).
pub(super) enum Observation {
    Gone,
    Alive { terminal: bool, job: Option<JobAt> },
}

/// Observe the target CR once: phase terminality + the mover Job, resolved the
/// same way the foreground `logs` command does it.
pub(super) async fn observe(
    ctx: &KubeCtx,
    target: LogsTarget,
    name: &str,
) -> Result<Observation, kube::Error> {
    let ns = ctx.namespace.as_str();
    match target {
        LogsTarget::Snapshot => {
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
            let Some(snap) = api.get_opt(name).await? else {
                return Ok(Observation::Gone);
            };
            let job = recorded_job(&snap, ns);
            Ok(Observation::Alive {
                terminal: snapshot_terminal(&snap),
                job,
            })
        }
        LogsTarget::Restore => {
            let api: Api<Restore> = Api::namespaced(ctx.client.clone(), ns);
            let Some(restore) = api.get_opt(name).await? else {
                return Ok(Observation::Gone);
            };
            // A list ERROR must propagate (caller retries) — treating it as
            // "no job" while terminal would end the stream before the final
            // pod is drained.
            let job = newest_restore_job(&ctx.client, &restore, ns).await?;
            Ok(Observation::Alive {
                terminal: restore_terminal(&restore),
                job,
            })
        }
    }
}

/// The newest pod of the mover Job `job`, by name. A list error is logged and
/// reads as "no pod yet" — the caller polls again.
pub(super) async fn newest_job_pod(ctx: &KubeCtx, job: &JobAt) -> Option<String> {
    let pods: Api<Pod> = Api::namespaced(ctx.client.clone(), &job.namespace);
    match pods
        .list(&ListParams::default().labels(&format!("{JOB_NAME_LABEL}={}", job.name)))
        .await
    {
        Ok(listed) => newest_pod(listed.items).map(|p| p.name_any()),
        Err(e) => {
            tracing::debug!(error = %e, "listing mover pods for log streaming");
            None
        }
    }
}

/// What one poll of [`stream_target_logs_when_ready`] decided.
pub(super) enum NextPod {
    /// Nothing further to stream: the CR is gone, or terminal with every pod
    /// drained (or no Job ever recorded).
    Done,
    /// Nothing to stream yet: poll again after a pause.
    Wait,
    /// Follow this pod — the Job's newest, not yet streamed.
    Stream { namespace: String, pod: String },
}

/// Poll the target once and decide which pod (if any) to follow next.
/// `streamed` is the pod already followed to completion.
pub(super) async fn next_pod(
    ctx: &KubeCtx,
    target: LogsTarget,
    name: &str,
    streamed: Option<&str>,
) -> NextPod {
    let (terminal, job) = match observe(ctx, target, name).await {
        // Deleted mid-run: nothing further to stream.
        Ok(Observation::Gone) => return NextPod::Done,
        Ok(Observation::Alive { terminal, job }) => (terminal, job),
        Err(e) => {
            tracing::debug!(error = %e, "observing CR for log streaming");
            return NextPod::Wait;
        }
    };
    // With nothing (new) to stream, a terminal CR is finished; a running one
    // may still produce a pod (or a retry attempt's new pod).
    let idle = if terminal {
        NextPod::Done
    } else {
        NextPod::Wait
    };
    // Terminal with no Job recorded: there are no logs to stream.
    let Some(job) = job else {
        return idle;
    };
    let Some(pod) = newest_job_pod(ctx, &job).await else {
        return idle;
    };
    if streamed == Some(pod.as_str()) {
        // Newest pod already streamed to completion: done once terminal,
        // otherwise wait for a retry attempt's new pod.
        return idle;
    }
    NextPod::Stream {
        namespace: job.namespace,
        pod,
    }
}

/// Best-effort companion for `snapshot now --logs` / `restore --logs`: wait
/// for the mover Job to exist, then follow the newest pod's logs to stdout.
/// Errors are retried (a just-created pod 400s `log_stream` until its
/// container starts — the common case, not a failure); only persistent ones
/// warn. The task exits on its own once the CR reaches a terminal phase and
/// the final pod's stream has been drained.
pub async fn stream_target_logs_when_ready(ctx: &KubeCtx, target: LogsTarget, name: &str) {
    const POLL: std::time::Duration = std::time::Duration::from_secs(2);
    // ~20s of consecutive stream failures before the user hears about it.
    const QUIET_FAILURES: u32 = 10;
    // A retried Job produces a new pod; keep following the newest unseen pod
    // until the CR is terminal and the last pod has been streamed.
    let mut streamed: Option<String> = None;
    let mut failures: u32 = 0;
    loop {
        let (namespace, pod) = match next_pod(ctx, target, name, streamed.as_deref()).await {
            NextPod::Done => return,
            NextPod::Wait => {
                tokio::time::sleep(POLL).await;
                continue;
            }
            NextPod::Stream { namespace, pod } => (namespace, pod),
        };
        let params = LogParams {
            follow: true,
            ..LogParams::default()
        };
        match stream_pod(ctx, &namespace, &pod, &params).await {
            Ok(()) => {
                // The follow stream ends when the container exits; loop to
                // catch a retry pod or finish at the terminal phase.
                streamed = Some(pod);
                failures = 0;
            }
            Err(e) => {
                // Most often "container is waiting to start": retry, don't quit.
                failures += 1;
                if failures == QUIET_FAILURES {
                    eprintln!(
                        "warning: cannot stream mover logs from pod {pod} yet ({e}); retrying"
                    );
                }
                tokio::time::sleep(POLL).await;
            }
        }
    }
}
