//! Error types for kopia subprocess invocation and JSON parsing.
//!
//! A terminal [`KopiaError`] must carry enough structured detail for the mover
//! to build a `status.failure` block (ADR §4.10): exit code, the last lines of
//! stderr, and a best-effort *error class* derived from kopia's stderr so the
//! controller can decide whether a retry is worthwhile.

use crate::humanize::{exit_code_desc, humanize_tail};

mod class;
mod server_class;
mod server_denial;
pub use class::{KopiaErrorClass, notfound_is_uninitialized, snapshot_skipped_unchanged};
pub use server_denial::ServerDenial;

/// How many trailing lines of stderr we retain on a failed invocation. Kopia
/// can print a lot of progress to stderr; the tail is where the actual error
/// message lands.
pub const STDERR_TAIL_LINES: usize = 20;

/// Errors produced while invoking kopia or parsing its `--json` output.
///
/// Each variant's `Display` is actionable — it names the operation, the failure,
/// and (for non-zero exits) the error class plus the stderr tail — so it can be
/// dropped straight into a `status.failure` block (ADR §4.10):
///
/// ```
/// use kopiur_kopia::{KopiaError, KopiaErrorClass};
///
/// let err = KopiaError::NonZeroExit {
///     args: "snapshot create".into(),
///     code: Some(1),
///     class: KopiaErrorClass::Locked,
///     stderr_tail: "repository is locked by another process".into(),
/// };
/// assert_eq!(
///     err.to_string(),
///     "kopia `snapshot create` failed (exit code 1, class Locked): \
///      repository is locked by another process",
/// );
/// // The class drives the retry decision; the stderr tail is recoverable.
/// assert_eq!(err.class(), KopiaErrorClass::Locked);
/// assert!(err.class().is_retryable());
/// assert_eq!(err.stderr_tail(), Some("repository is locked by another process"));
///
/// // A timeout names the args and elapsed seconds, and maps to a retryable class.
/// let to = KopiaError::Timeout { args: "maintenance run --full".into(), seconds: 3600 };
/// assert_eq!(to.to_string(), "kopia `maintenance run --full` timed out after 3600s");
/// assert_eq!(to.class(), KopiaErrorClass::RepositoryUnavailable);
/// ```
#[derive(thiserror::Error, Debug)]
pub enum KopiaError {
    /// Writing kopia's OUTPUT to the consumer failed. kopia spawned and ran
    /// fine; the sink — a `streamExec` restore's exec stdin — broke.
    ///
    /// Separate from [`KopiaError::Spawn`] because it used to BE `Spawn`, and
    /// that misattribution actively cost debugging time: a `streamExec` restore
    /// whose consumer pipe broke reported "failed to spawn kopia binary `kopia`:
    /// broken pipe", sending the reader after a missing binary that was in fact
    /// running. The three fallible halves of the streaming copy — the sink write,
    /// the stderr read, and the child wait — are not interchangeable and must not
    /// share one error.
    #[error("could not stream kopia `{args}` output into the consumer: {source}")]
    OutputSink {
        /// The kopia argv whose output was being streamed.
        args: String,
        /// Underlying I/O error from the SINK, not from kopia.
        #[source]
        source: std::io::Error,
    },

    /// The kopia binary could not be spawned at all (missing binary, not
    /// executable, fork failure). Carries the OS error.
    #[error("failed to spawn kopia binary `{binary}`: {source}")]
    Spawn {
        /// Path we attempted to execute.
        binary: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// kopia ran but exited with a non-zero status. Carries everything needed
    /// to build a `status.failure` block.
    ///
    /// `Display` renders a clean exit code (no `Some(1)` `Debug` leak) and a
    /// **humanized** stderr extract (progress noise dropped, volatile temp-path
    /// fragments stripped) — this is what reaches Warning Events,
    /// `status.failure.message`, and logs. The full raw tail is preserved in the
    /// `stderr_tail` field (surfaced via `status.failure.stderrTail`) for
    /// debugging; read it with [`stderr_tail`](Self::stderr_tail).
    #[error(
        "kopia `{args}` failed ({}, class {class}): {}",
        exit_code_desc(.code),
        humanize_tail(.stderr_tail)
    )]
    NonZeroExit {
        /// The subcommand + args that were run (for diagnostics; secrets are
        /// passed via env, never argv).
        args: String,
        /// Process exit code, if one was reported (None if killed by signal).
        code: Option<i32>,
        /// Best-effort error classification from stderr.
        class: KopiaErrorClass,
        /// The last [`STDERR_TAIL_LINES`] lines of stderr, joined by newlines.
        stderr_tail: String,
    },

    /// kopia exited 0 (or produced output) but the JSON could not be parsed
    /// into the expected type — usually a kopia version skew.
    #[error("failed to parse kopia JSON output for `{context}`: {source}")]
    Json {
        /// What we were trying to parse (e.g. "snapshot create result").
        context: String,
        /// The serde error.
        #[source]
        source: serde_json::Error,
    },

    /// The process feeding kopia's stdin did not finish successfully, so the
    /// snapshot was deliberately aborted before kopia wrote any manifest.
    ///
    /// Distinct from [`KopiaError::NonZeroExit`]: kopia itself was fine — it was
    /// killed on purpose. Surfacing that difference is what tells an operator
    /// "your dump command failed" rather than "the backup tool failed".
    #[error(
        "snapshot aborted: {detail}{}",
        if stderr_tail.is_empty() { String::new() } else { format!(" (kopia stderr: {stderr_tail})") }
    )]
    StdinProducerFailed {
        /// What went wrong with the producer, already free of any streamed data.
        detail: String,
        /// Bounded tail of kopia's own stderr, for context.
        stderr_tail: String,
    },

    /// The stdin producer exited **successfully** having written ZERO bytes, so
    /// the snapshot was aborted before any manifest was written.
    ///
    /// Deliberately a failure rather than an empty snapshot. A producer's exit
    /// status cannot be trusted to catch this on its own: `pg_dump` exits 0
    /// against an instance it cannot see any databases in, `mysqldump` exits 0
    /// when its credentials grant nothing, and a `sh -c 'a | b'` pipeline reports
    /// only `b`'s status. Committing the result would put a zero-byte "restore
    /// point" into the repository that retention keeps and a restore would
    /// cheerfully write over a live database with.
    #[error(
        "snapshot aborted: the stdin producer exited 0 but wrote no data, so nothing was saved. \
         Fix: make sure `workloadExec.command` writes to stdout (a dump with no visible \
         databases can print nothing); in a `sh -c` pipeline add `set -o pipefail`. Args: \
         {args}{}",
        if stderr_tail.is_empty() { String::new() } else { format!(" (kopia stderr: {stderr_tail})") }
    )]
    StdinProducerWroteNothing {
        /// The kopia argv, for correlation with the Job log.
        args: String,
        /// Bounded tail of kopia's own stderr. NEVER the producer's stdout — that
        /// is the user's data and this crate offers no path by which it could
        /// reach an error message.
        stderr_tail: String,
    },

    /// We expected a JSON object/array on stdout but found none (kopia printed
    /// only progress / nothing) even though it exited **0**.
    ///
    /// `stderr_tail` is what makes this diagnosable. Without it the variant
    /// carried neither a reason nor an exit code, so a kopia that exited
    /// cleanly and explained itself on stderr was indistinguishable from a
    /// kopia that said nothing at all — the whole of #351.
    #[error("no JSON output found on stdout for `{context}`: {stderr_tail}")]
    EmptyOutput {
        /// What we were trying to parse.
        context: String,
        /// The trailing stderr lines, which is where kopia explains a silent
        /// success. Empty when kopia really did say nothing.
        stderr_tail: String,
    },

    /// The operation exceeded its configured timeout and was killed.
    #[error("kopia `{args}` timed out after {seconds}s")]
    Timeout {
        /// The subcommand + args that were run.
        args: String,
        /// The timeout that elapsed, in seconds.
        seconds: u64,
    },
}

impl KopiaError {
    /// The error class for this error, for retry decisions and metrics. Spawn,
    /// JSON-parse, empty-output, and timeout errors map to a fixed class;
    /// non-zero exits carry their own classification.
    pub fn class(&self) -> KopiaErrorClass {
        match self {
            KopiaError::NonZeroExit { class, .. } => *class,
            // A spawn failure is environmental (bad image / missing binary) —
            // retrying the same pod won't help, treat as Unknown/non-retryable.
            KopiaError::Spawn { .. } => KopiaErrorClass::Unknown,
            KopiaError::Json { .. } | KopiaError::EmptyOutput { .. } => KopiaErrorClass::Unknown,
            // The repository was never at fault — the consumer's pipe was. Re-running
            // re-runs the same consumer command, so this is terminal for the operator.
            KopiaError::OutputSink { .. } => KopiaErrorClass::Unknown,
            // Timeouts are usually a slow backend → worth a retry.
            KopiaError::Timeout { .. } => KopiaErrorClass::RepositoryUnavailable,
            // Both stdin-producer failures: the repository was never at fault —
            // the user's dump command was. Re-running the same command would
            // reproduce the same failure, or the same empty output, so the fix
            // is in the workload or the policy, never in another attempt.
            //
            // They share ONE arm deliberately. These two comments used to sit on
            // separate arms and drifted: one kept the honest scope below while
            // the other went on claiming outright that the failure is not
            // retried. Same class, same reasoning, one arm — so the claim cannot
            // rot on only one half again.
            //
            // NOTE what this class does and does NOT do. It makes the failure
            // TERMINAL for the operator: `MoverError::retry_recommended()` is
            // false, so `status.failure.retryRecommended` says so and the
            // controller does not treat the run as retryable. It does NOT stop
            // the Kubernetes Job from retrying — the mover exits non-zero and the
            // Job's own `backoffLimit` (default 2) may schedule replacement pods
            // that re-exec the producer's command. Preventing that needs the Job
            // DELETED, the way the wedged-pod path in `controller::snapshot`
            // does; nothing reads `retryRecommended` today. Tracked separately.
            KopiaError::StdinProducerFailed { .. }
            | KopiaError::StdinProducerWroteNothing { .. } => KopiaErrorClass::Unknown,
        }
    }

    /// Which of a repository server's two checks refused this command, for an error of
    /// class [`KopiaErrorClass::ServerAccessDenied`]. The two need different fixes; see
    /// [`ServerDenial::message`].
    pub fn server_denial(&self) -> Option<ServerDenial> {
        if self.class() != KopiaErrorClass::ServerAccessDenied {
            return None;
        }
        self.stderr_tail().map(ServerDenial::from_stderr)
    }

    /// The trailing stderr lines, if this error captured any.
    pub fn stderr_tail(&self) -> Option<&str> {
        match self {
            KopiaError::NonZeroExit { stderr_tail, .. } => Some(stderr_tail.as_str()),
            // An exit-0-with-no-JSON keeps its stderr too, so `status.failure`
            // shows kopia's own words instead of a bare "class Unknown".
            KopiaError::EmptyOutput { stderr_tail, .. } if !stderr_tail.is_empty() => {
                Some(stderr_tail.as_str())
            }
            // Bounded kopia stderr only. The producer's own diagnostics ride in
            // `detail`, and its STDOUT — the backup data — is never captured at all.
            KopiaError::StdinProducerFailed { stderr_tail, .. }
            | KopiaError::StdinProducerWroteNothing { stderr_tail, .. }
                if !stderr_tail.is_empty() =>
            {
                Some(stderr_tail.as_str())
            }
            _ => None,
        }
    }
}

/// Keep only the last `STDERR_TAIL_LINES` non-empty-trimmed lines of a stderr
/// blob, joined by newlines. Used when building a [`KopiaError::NonZeroExit`].
pub(crate) fn tail_lines(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(STDERR_TAIL_LINES);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests;
