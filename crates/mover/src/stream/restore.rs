//! The restore direction: a snapshot's virtual file fed into a consumer's stdin.

use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::{Api, ResourceExt};
use tokio::io::AsyncWriteExt;

use super::{
    EXEC_START_TIMEOUT, ExecVerdict, STATUS_AFTER_FAILURE, consumer_attach_params,
    consumer_failure_detail, drain_stderr, exec_start_timeout_message, producer_failure_message,
    resolve_pod, stdin_holding_command, timeout_message, verdict_of,
};
use crate::error::{MoverError, Result};
use crate::workspec::StreamExecSpec;

/// Feed a restored virtual file into a command's stdin in a running pod.
///
/// The mirror of [`feed_from_pod`](super::feed_from_pod). Both halves must
/// succeed: kopia must read the object cleanly AND the consuming command must
/// exit 0 — a `psql` that failed halfway leaves a half-loaded database, and
/// reporting that as a completed restore would be worse than reporting nothing.
pub async fn restore_into_pod<R: kopiur_kopia::Route>(
    client: &kube::Client,
    kopia: &kopiur_kopia::ReadSession<R>,
    spec: &StreamExecSpec,
    object_id: &str,
) -> Result<()> {
    let timeout = Duration::from_secs(spec.timeout_seconds);
    let pod = resolve_pod(client, &spec.namespace, &spec.pod_selector).await?;
    let pod_name = pod.name_any();

    let api: Api<Pod> = Api::namespaced(client.clone(), &spec.namespace);
    let params = consumer_attach_params(spec.container.as_deref());
    // Wrapped, not raw: see `stdin_holding_command`. An unwrapped consumer silently
    // truncates the restore. The producer side is NOT wrapped — it reads the pod's
    // stdout, which is unaffected.
    let attach = api.exec(&pod_name, stdin_holding_command(&spec.command), &params);
    let mut attached = tokio::time::timeout(EXEC_START_TIMEOUT, attach)
        .await
        .map_err(|_| MoverError::StreamExecFailed {
            detail: exec_start_timeout_message(&pod_name, &spec.namespace),
        })?
        .map_err(|e| MoverError::StreamExecFailed {
            detail: format!(
                "could not exec into pod `{pod_name}`: {e}. Fix: allow the kopiur mover \
                 ServiceAccount `pods/exec` in namespace `{}`, and make sure the target \
                 container has `/bin/sh` (streamExec restores cannot use a distroless image)",
                spec.namespace
            ),
        })?;

    let mut stdin = attached
        .stdin()
        .ok_or_else(|| MoverError::StreamExecFailed {
            detail: "the exec stream provided no stdin channel".to_string(),
        })?;
    let mut errs = attached.stderr();
    let mut status_fut = attached.take_status();

    let mut stderr_tail = String::new();
    let shipped = {
        let ship = async {
            // `show_to` streams the object straight into the exec's stdin, bounded
            // by THIS consumer's own `workloadExec.timeout` rather than by the
            // client-wide `spec.options.operationTimeout` (#451): sharing the
            // latter would let a large restore fail with a `Timeout` naming
            // kopia's argv, pointing the user at a knob unrelated to the restore.
            let r = kopia.show_to(object_id, Some(timeout), &mut stdin).await;
            // Close stdin so the consumer sees EOF and can finish (psql will not exit
            // while its input is still open).
            let _ = stdin.shutdown().await;
            drop(stdin);
            r
        };
        match errs.as_mut() {
            Some(e) => {
                let (r, tail) =
                    tokio::time::timeout(timeout, async { tokio::join!(ship, drain_stderr(e)) })
                        .await
                        .map_err(|_| MoverError::StreamExecFailed {
                            detail: timeout_message(
                                &pod_name,
                                &spec.command,
                                timeout,
                                "spec.target.streamExec.workloadExec",
                            ),
                        })?;
                stderr_tail = tail;
                r
            }
            None => tokio::time::timeout(timeout, ship).await.map_err(|_| {
                MoverError::StreamExecFailed {
                    detail: timeout_message(
                        &pod_name,
                        &spec.command,
                        timeout,
                        "spec.target.streamExec.workloadExec",
                    ),
                }
            })?,
        }
    };
    // On a SHIP failure the exec `Status` is the authoritative statement of what
    // happened — kube-rs closes our stdin precisely BECAUSE it received one — so
    // consult it before giving up. Returning here without it (which this path used
    // to do) throws away the exit reason at the exact moment it is needed, leaving
    // the operator with "broken pipe". Bounded by a short fixed budget, not the
    // consumer's: the frame has already arrived if it is coming at all.
    let ship_err = match shipped {
        Ok(()) => None,
        Err(e) => {
            let verdict = match status_fut.take() {
                Some(f) => match tokio::time::timeout(STATUS_AFTER_FAILURE, f).await {
                    Ok(st) => verdict_of(st),
                    Err(_) => ExecVerdict::NoStatus,
                },
                None => ExecVerdict::NoStatus,
            };
            Some((e, verdict))
        }
    };
    if let Some((e, verdict)) = ship_err {
        return Err(MoverError::StreamExecFailed {
            detail: consumer_failure_detail(&spec.file_name, &e, &stderr_tail, &verdict),
        });
    }

    let verdict = match status_fut {
        Some(f) => match tokio::time::timeout(timeout, f).await {
            Ok(s) => verdict_of(s),
            Err(_) => {
                return Err(MoverError::StreamExecFailed {
                    detail: timeout_message(
                        &pod_name,
                        &spec.command,
                        timeout,
                        "spec.target.streamExec.workloadExec",
                    ),
                });
            }
        },
        None => ExecVerdict::NoStatus,
    };
    match verdict {
        ExecVerdict::Success => {
            tracing::info!(pod = %pod_name, file = %spec.file_name, "stream restore consumer finished");
            Ok(())
        }
        other => Err(MoverError::StreamExecFailed {
            detail: producer_failure_message(&other, &pod_name, &spec.command, &stderr_tail),
        }),
    }
}
