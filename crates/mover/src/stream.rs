//! Streamed command sources: exec a command in a running workload pod and move its
//! bytes to or from kopia without ever touching a filesystem.
//!
//! # Where the correctness lives
//!
//! A backup here has TWO ways to fail that a filesystem backup does not: the
//! producer can fail after writing bytes, and the exec connection can drop
//! mid-transfer. Both must be impossible to mistake for success, because kopia
//! cannot tell the difference on its own — from its side, a dropped connection and
//! a clean finish both look like EOF on stdin.
//!
//! The guard is the exec STATUS, not the byte stream:
//!
//! * `Some(status == "Success")` — the command exited 0. Only then do we let kopia
//!   see EOF and commit ([`kopiur_kopia::StdinOutcome::Commit`]).
//! * `Some(other)` — the command failed. Abort.
//! * `None` — the status channel closed without a verdict, i.e. the websocket died.
//!   The stdout reader will have returned a perfectly clean EOF, so this is the ONLY
//!   signal distinguishing "finished" from "connection dropped mid-dump". Abort.
//! * timeout / IO error — abort.
//!
//! Aborting kills kopia with its stdin still open, so no manifest is ever written
//! (see [`kopiur_kopia::DirectClient::snapshot_create_stdin_outcome_with`]).
//!
//! # Where the data does NOT go
//!
//! The producer's stdout is a database dump. It is copied pipe-to-pipe and is never
//! collected into a `String`, logged, attached to an error, or written to a CR
//! status. Only stderr is captured, and only a bounded tail of it.

use std::time::Duration;

mod feed;
mod pipe;
mod pod;
mod restore;
mod verdict;

pub use feed::feed_from_pod;
pub use pipe::{drain_stderr, pump};
pub use pod::{
    STREAM_WRAPPER_ARGV0, consumer_attach_params, exec_client, pick_stream_pod,
    producer_attach_params, resolve_pod, stdin_holding_command,
};
pub use restore::restore_into_pod;
pub use verdict::{
    ExecVerdict, consumer_failure_detail, exec_start_timeout_message, object_read_failure_message,
    producer_failure_message, timeout_message, verdict_of,
};

#[cfg(test)]
use pod::clear_exec_timeouts;

/// Bytes of exec stderr kept for diagnostics. Bounded because the point of the cap
/// is that an operator sees WHY a dump failed without the failure message becoming
/// unbounded — and because stderr is the one stream from a database command that
/// could plausibly echo data.
pub const EXEC_STDERR_CAP: usize = 8 * 1024;

/// Buffer for the exec stdout/stdin duplex pipes.
///
/// kube-rs defaults these to 1 KiB (`remote_command.rs: MAX_BUF_SIZE`), which would
/// make a multi-gigabyte logical dump crawl — one wakeup per kilobyte. 4 MiB keeps
/// the websocket saturated. Backpressure still works end to end: a full duplex
/// blocks the message loop, which stops reading the socket, which TCP-backpressures
/// the kubelet, which blocks the producer's `write(2)`.
pub const EXEC_STREAM_BUF: usize = 4 * 1024 * 1024;

/// Exec stderr never exceeds a line or two of diagnostics; keep its buffer small.
pub const EXEC_STDERR_BUF: usize = 64 * 1024;

/// How long the exec UPGRADE itself may take, before any data moves.
///
/// Deliberately a short fixed budget rather than the producer's own
/// `workloadExec.timeout`. Those are different failures with different fixes:
/// establishing the SPDY/websocket upgrade against the apiserver is a control-plane
/// round trip that either works in seconds or is not going to, while the timeout the
/// user configured is the budget for their DUMP. Spending a two-hour dump budget
/// waiting for an attach that will never succeed turns an immediate, obvious
/// "cannot exec into this pod" into a two-hour silent hang, and the message that
/// eventually appears points at the wrong knob.
pub const EXEC_START_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for the exec `Status` AFTER the transfer has already failed.
///
/// Short and fixed on purpose. kube-rs closes our stdin because it received the
/// `Status` frame, so by the time we are handling a broken sink the frame has
/// either arrived or is not coming — waiting the consumer's whole timeout would
/// add minutes to a failure that is already decided.
pub const STATUS_AFTER_FAILURE: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests;
