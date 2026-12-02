//! The backup direction: a producer's stdout fed into kopia's stdin.

use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kopiur_kopia::StdinOutcome;
use kube::{Api, ResourceExt};

use super::{
    EXEC_START_TIMEOUT, ExecVerdict, drain_stderr, exec_start_timeout_message,
    producer_attach_params, producer_failure_message, pump, resolve_pod, timeout_message,
    verdict_of,
};
use crate::workspec::StreamExecSpec;

/// Run a stream producer and feed its stdout into `stdin`, returning the outcome
/// kopia's runner needs.
///
/// The contract that matters: this returns [`StdinOutcome::Commit`] ONLY when the
/// exec reported `Success`. Everything else — non-zero exit, a dropped connection
/// (`NoStatus`), a timeout, or an IO error — returns `Abort`, which kills kopia with
/// stdin still open so no manifest is ever written.
///
/// `stdout` is copied pipe-to-pipe and never inspected. `on_failure` receives the
/// operator-facing message, which contains only the verdict and a bounded stderr
/// tail.
pub async fn feed_from_pod(
    client: &kube::Client,
    spec: &StreamExecSpec,
    stdin: &mut kopiur_kopia::StdinWriter<'_>,
    failure: &mut Option<String>,
) -> StdinOutcome {
    let timeout = Duration::from_secs(spec.timeout_seconds);
    let pod = match resolve_pod(client, &spec.namespace, &spec.pod_selector).await {
        Ok(p) => p,
        Err(e) => {
            *failure = Some(e.to_string());
            return StdinOutcome::Abort;
        }
    };
    let pod_name = pod.name_any();

    let api: Api<Pod> = Api::namespaced(client.clone(), &spec.namespace);
    let params = producer_attach_params(spec.container.as_deref());
    let attach = api.exec(&pod_name, spec.command.clone(), &params);
    // The UPGRADE gets its own short budget; `timeout` is the DUMP's budget and is
    // spent below on the transfer. See [`EXEC_START_TIMEOUT`].
    let mut attached = match tokio::time::timeout(EXEC_START_TIMEOUT, attach).await {
        Ok(Ok(a)) => a,
        Ok(Err(e)) => {
            *failure = Some(format!(
                "could not exec into pod `{pod_name}`: {e}. Fix: allow the kopiur mover \
                 ServiceAccount `pods/exec` in namespace `{}`",
                spec.namespace
            ));
            return StdinOutcome::Abort;
        }
        Err(_) => {
            *failure = Some(exec_start_timeout_message(&pod_name, &spec.namespace));
            return StdinOutcome::Abort;
        }
    };

    let Some(mut out) = attached.stdout() else {
        *failure = Some("the exec stream provided no stdout channel".to_string());
        return StdinOutcome::Abort;
    };
    let mut errs = attached.stderr();
    let status_fut = attached.take_status();

    // Pump stdout→kopia and drain stderr TOGETHER. Both channels ride one websocket,
    // so leaving stderr unread would eventually block the message loop and stall the
    // dump — a hang that would look exactly like a slow database.
    let mut stderr_tail = String::new();
    let transfer = async {
        match errs.as_mut() {
            Some(e) => {
                let (pumped, tail) = tokio::join!(pump(&mut out, stdin), drain_stderr(e));
                stderr_tail = tail;
                pumped
            }
            None => pump(&mut out, stdin).await,
        }
    };

    let pumped = match tokio::time::timeout(timeout, transfer).await {
        Ok(r) => r,
        Err(_) => {
            *failure = Some(timeout_message(
                &pod_name,
                &spec.command,
                timeout,
                "spec.sources[].stream.workloadExec",
            ));
            return StdinOutcome::Abort;
        }
    };
    if let Err(e) = pumped {
        *failure = Some(format!(
            "the dump stream from pod `{pod_name}` broke mid-transfer: {e}. The snapshot was \
             discarded"
        ));
        return StdinOutcome::Abort;
    }

    // THE decision point. stdout reaching EOF proves nothing — a dropped websocket
    // ends the stream just as cleanly as a finished command — so the verdict comes
    // from the status channel and nowhere else.
    let verdict = match status_fut {
        Some(f) => match tokio::time::timeout(timeout, f).await {
            Ok(s) => verdict_of(s),
            Err(_) => {
                *failure = Some(timeout_message(
                    &pod_name,
                    &spec.command,
                    timeout,
                    "spec.sources[].stream.workloadExec",
                ));
                return StdinOutcome::Abort;
            }
        },
        None => ExecVerdict::NoStatus,
    };

    match verdict {
        ExecVerdict::Success => {
            let bytes = pumped.unwrap_or(0);
            tracing::info!(
                pod = %pod_name,
                bytes,
                file = %spec.file_name,
                "stream producer finished; committing the snapshot"
            );
            // The count is load-bearing, not telemetry: the runner refuses to
            // commit a ZERO-byte snapshot. A `pg_dump` that exits 0 while seeing
            // no databases, or a `sh -c 'a | b'` pipeline whose first stage died
            // (only `b`'s status is reported), reaches here as a clean Success —
            // and an empty dump is not a backup.
            StdinOutcome::Commit { bytes }
        }
        other => {
            *failure = Some(producer_failure_message(
                &other,
                &pod_name,
                &spec.command,
                &stderr_tail,
            ));
            StdinOutcome::Abort
        }
    }
}
