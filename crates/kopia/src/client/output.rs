//! What every runner does with a finished (or finishing) kopia process's
//! output: drain stderr, build the non-zero-exit error, decode a
//! `snapshot create` result. One home each, so the runners cannot drift.

use tokio::io::{AsyncBufReadExt, BufReader};

use super::RawOutput;
use super::arg::Redactor;
use super::connected::Endpoint;
use crate::error::{KopiaError, tail_lines};
use crate::model::{SnapshotCreateOutcome, SnapshotCreateResult};

/// The structured error for a kopia run that exited non-zero: `args` is the
/// display argv, the class is classified from `stderr` as `endpoint` words it, and
/// the stderr tail is carried so the user sees kopia's own reason. Every runner
/// builds its non-zero-exit error here, so they cannot drift.
pub(super) fn non_zero_exit(
    args: String,
    code: Option<i32>,
    stderr: &str,
    endpoint: Endpoint,
) -> KopiaError {
    KopiaError::NonZeroExit {
        args,
        code,
        class: endpoint.classify(stderr),
        stderr_tail: tail_lines(stderr),
    }
}

/// Decode a SUCCESSFUL `snapshot create` run into its outcome: the trailing JSON
/// result, or [`SnapshotCreateOutcome::Unchanged`] when kopia deliberately wrote
/// no manifest (`ignoreIdenticalSnapshots`, said only on stderr), or an
/// [`KopiaError::EmptyOutput`] carrying the stderr tail for any other silence.
pub(super) fn decode_create_outcome(out: &RawOutput) -> Result<SnapshotCreateOutcome, KopiaError> {
    match extract_json(&out.stdout) {
        Some(json) => serde_json::from_str::<SnapshotCreateResult>(json)
            .map(|r| SnapshotCreateOutcome::Created(Box::new(r)))
            .map_err(|source| KopiaError::Json {
                context: "snapshot create result".to_string(),
                source,
            }),
        None if crate::error::snapshot_skipped_unchanged(&out.stderr) => {
            Ok(SnapshotCreateOutcome::Unchanged)
        }
        None => Err(KopiaError::EmptyOutput {
            context: "snapshot create result".to_string(),
            stderr_tail: tail_lines(&out.stderr),
        }),
    }
}

/// Drain a kopia stderr pipe to EOF, emitting each non-empty line at
/// `debug!(target: "kopia")` so kopia's real progress and log output is visible
/// in `kubectl logs` with `RUST_LOG=kopia=debug` — for every runner — while
/// returning the full text (line endings included) for the failure tail carried
/// by [`KopiaError::NonZeroExit`].
///
/// **Always drains to EOF.** Lines are read as BYTES (`read_until`), never as
/// `&str`: a UTF-8 read would fail on the first invalid byte, and stopping
/// there would drop the pipe's read end while kopia still runs — its next
/// stderr write then hits EPIPE/SIGPIPE, which can kill a stdin-fed snapshot or
/// a streaming restore mid-flight. Even a genuine io error finishes draining
/// (into a sink) before it is returned, so kopia never writes into a closed
/// pipe on our account.
///
/// **Invalid UTF-8 is decoded lossily** (U+FFFD), per line. Valid UTF-8 comes
/// back byte for byte. Lossy is the deliberate policy for every runner: stderr
/// is diagnostics only — it never carries stream data, and the run's outcome is
/// decided by kopia's exit status and stdout — so a stray non-UTF-8 byte (a
/// non-UTF-8 file name in a warning, say) must not turn a successful run into a
/// failure. Previously `run_with_env` failed mid-stream on it (the EPIPE hazard
/// above), `run_raw_streaming` failed at EOF with an io error
/// misattributed to the kopia binary, and `StdioDrains` swallowed it into an
/// empty string, losing the whole diagnostic; all three now keep the text.
///
/// **The run's secret arguments are redacted here**, before a line is logged or
/// returned, so no error built from the text can carry one.
pub(super) async fn drain_stderr_logged(
    pipe: impl tokio::io::AsyncRead + Unpin,
    secrets: Redactor,
) -> std::io::Result<String> {
    let mut reader = BufReader::new(pipe);
    let mut buf = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => return Ok(buf),
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = secrets.redact(&text);
                let trimmed = text.trim_end_matches(['\n', '\r']);
                if !trimmed.is_empty() {
                    tracing::debug!(target: "kopia", "{trimmed}");
                }
                buf.push_str(&text);
            }
            Err(e) => {
                // Keep the pipe flowing until kopia closes it; the error is
                // still the answer.
                let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
                return Err(e);
            }
        }
    }
}

/// Extract the JSON result from kopia stdout. kopia prints a single JSON object
/// or array; progress goes to stderr. We find the first `{` or `[` and return
/// the trimmed remainder, which is the JSON value. Returns `None` if stdout
/// contains no `{`/`[`.
pub(super) fn extract_json(stdout: &str) -> Option<&str> {
    let trimmed = stdout.trim();
    let start = trimmed.find(['{', '['])?;
    Some(trimmed[start..].trim())
}
