//! The exec verdict a stream transfer ended with, and the operator-facing
//! failure text built from it. Pure, so every message is unit-asserted.

use std::time::Duration;

use super::EXEC_START_TIMEOUT;

/// The verdict an exec ended with, derived from the websocket status channel.
///
/// `None` from `take_status()` is deliberately its own arm rather than folded into
/// failure-with-no-message: it is the connection-dropped case, and telling an
/// operator "the exec connection closed without reporting an exit status" instead of
/// "the command failed" is the difference between suspecting the network and
/// suspecting their dump command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecVerdict {
    /// The command exited 0.
    Success,
    /// The command exited non-zero (or the API server reported a failure).
    Failed(String),
    /// The status channel closed without a verdict — the connection dropped.
    NoStatus,
}

/// Turn a websocket exec status into an [`ExecVerdict`]. Pure, so the mapping is
/// unit-testable without a cluster.
pub fn verdict_of(
    status: Option<k8s_openapi::apimachinery::pkg::apis::meta::v1::Status>,
) -> ExecVerdict {
    match status {
        Some(s) if s.status.as_deref() == Some("Success") => ExecVerdict::Success,
        Some(s) => ExecVerdict::Failed(s.message.unwrap_or_else(|| "non-zero exit".to_string())),
        None => ExecVerdict::NoStatus,
    }
}

/// The actionable failure message for a producer that did not succeed.
pub fn producer_failure_message(
    verdict: &ExecVerdict,
    pod: &str,
    command: &[String],
    stderr_tail: &str,
) -> String {
    let head = match verdict {
        ExecVerdict::Success => "the producer succeeded".to_string(),
        ExecVerdict::Failed(detail) => {
            format!("the stream command {command:?} in pod `{pod}` failed: {detail}")
        }
        ExecVerdict::NoStatus => format!(
            "the exec connection to pod `{pod}` closed without reporting an exit status, so the \
             dump cannot be assumed complete. The snapshot was discarded"
        ),
    };
    if stderr_tail.trim().is_empty() {
        head
    } else {
        format!("{head}; stderr: {}", stderr_tail.trim())
    }
}

/// Timeout message for a producer/consumer that overran its budget.
pub fn timeout_message(pod: &str, command: &[String], timeout: Duration, field: &str) -> String {
    format!(
        "the stream command {command:?} in pod `{pod}` did not finish within {}s; the snapshot \
         was discarded, so no partial dump was kept. Fix: raise `{field}.timeout`, or make the \
         command faster",
        timeout.as_secs()
    )
}

/// The what/why/fix text for an exec that never finished upgrading. Pure so the
/// exact wording is unit-asserted.
pub fn exec_start_timeout_message(pod: &str, namespace: &str) -> String {
    format!(
        "the exec into pod `{pod}` did not start within {}s, so no snapshot was written. This \
         is not `workloadExec.timeout`, and raising it will not help. Fix: check that the API \
         server can reach the kubelet on `{namespace}/{pod}`'s node, that no NetworkPolicy or \
         webhook blocks `pods/exec`, and that the container is running",
        EXEC_START_TIMEOUT.as_secs()
    )
}

/// The message for a failure while reading the snapshot's virtual file out of the
/// repository. Pure so the exact text is unit-asserted.
///
/// A TIMEOUT is translated to name the field the user actually set. Left as the
/// raw [`kopiur_kopia::KopiaError::Timeout`] it would quote kopia's argv (`show
/// <object-id>`) and a seconds count with no hint which knob produced them — the
/// same blames-the-wrong-knob failure that [`EXEC_START_TIMEOUT`] exists to
/// avoid. It also says what it means for the CONSUMER: its stdin was cut short,
/// so whatever it had already applied is a partial load.
pub fn object_read_failure_message(file_name: &str, err: &kopiur_kopia::KopiaError) -> String {
    match err {
        kopiur_kopia::KopiaError::Timeout { seconds, .. } => format!(
            "reading `{file_name}` from the snapshot did not finish within {seconds}s, so the \
             restore stopped mid-stream and the command may have applied a partial load. Fix: \
             raise `spec.target.streamExec.workloadExec.timeout`, or check whether the \
             repository backend is stalling"
        ),
        other => format!("reading `{file_name}` from the snapshot failed: {other}"),
    }
}

/// [`object_read_failure_message`] plus whatever the CONSUMER said before it died.
///
/// A broken sink means the consumer's stdin closed under us, and kube-rs closes it
/// for exactly one reason: the exec message loop `break`s on the server's `Status`
/// frame, which arrives when the command has EXITED. So the interesting fact is
/// never "broken pipe" — it is why the command exited, and the command already
/// said so on its stderr.
///
/// That stderr was being captured and then thrown away on this path, which is how
/// a `streamExec` restore came to report a bare transport error with the one line
/// that explains it sitting unused in a local.
pub fn consumer_failure_detail(
    file_name: &str,
    err: &kopiur_kopia::KopiaError,
    stderr_tail: &str,
    verdict: &ExecVerdict,
) -> String {
    let base = object_read_failure_message(file_name, err);
    let tail = stderr_tail.trim();
    let sink = matches!(err, kopiur_kopia::KopiaError::OutputSink { .. });
    // The exec Status is the authoritative "why": kube-rs closed our stdin because
    // it arrived. Exhaustive over `ExecVerdict` so a new verdict has to decide what
    // it means here rather than silently reading as "no status".
    let why = match verdict {
        ExecVerdict::Failed(detail) => Some(format!("the command exited: {detail}")),
        // Success beside a broken sink is a real shape, not a contradiction: the
        // command finished (and closed its stdin) before we finished writing.
        ExecVerdict::Success if sink => Some(
            "the command exited successfully before the transfer finished; it must read \
             its stdin to the end"
                .to_string(),
        ),
        ExecVerdict::Success | ExecVerdict::NoStatus => None,
    };
    let had_why = why.is_some();
    let mut out = base;
    if let Some(why) = why {
        out = format!("{out}. {why}");
    }
    if !tail.is_empty() {
        out = format!("{out}. Command stderr: {tail}");
    } else if sink && !had_why {
        out = format!(
            "{out}. The command exited before the transfer finished, with no stderr and \
             no exit status. Fix: check the mover Job's logs, and that the command reads its \
             stdin to the end"
        );
    }
    out
}
