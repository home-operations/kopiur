//! Stdin-fed snapshots (`kopia snapshot create <root> --stdin-file <name>`):
//! the producer/runner lifecycle types, the bounded finalize, and the runner
//! that keeps the commit decision.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::task::JoinHandle;

use super::output::{decode_create_outcome, drain_stderr_logged, non_zero_exit};
use super::process::kill_and_reap;
use super::snapshot::snapshot_create_args;
use super::{KopiaClient, RawOutput, SnapshotCreateOptions};
use crate::error::{KopiaError, tail_lines};
use crate::model::SnapshotCreateOutcome;

/// Fallback budget for kopia's finalize step after a stdin-fed snapshot's writer
/// closes, when neither the caller nor the client supplies one.
///
/// Generous on purpose — at EOF a `--stdin-file` snapshot has already streamed
/// almost all of its content blobs, so the remaining work is the last blob plus
/// the manifest, and a slow object store can still make that take minutes. The
/// value is not a performance knob; it is the difference between "this run fails
/// with a Timeout" and "this mover Job never ends".
pub const DEFAULT_STDIN_FINALIZE_TIMEOUT: Duration = Duration::from_secs(3600);

/// Grace a caller should add on top of a producer's own timeout when asking
/// [`KopiaClient::snapshot_create_stdin_outcome_with`] to bound kopia's finalize.
///
/// The producer phase is already bounded by the work spec's
/// `workloadExec.timeout`; this covers the phase AFTER it, which no existing
/// timeout owned.
pub const STDIN_FINALIZE_GRACE: Duration = Duration::from_secs(600);

/// What a stdin producer decided, handed back from the `feed` closure of
/// [`KopiaClient::snapshot_create_stdin_outcome_with`].
///
/// An enum rather than a `bool` because the two arms are not "success/failure" — they
/// are two different LIFECYCLE instructions for a live child process, and getting them
/// backwards silently commits a truncated backup. Naming them forces the caller to say
/// which one it means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdinOutcome {
    /// The producer finished successfully, having written `bytes` to the writer.
    /// Let kopia see EOF, finalize the snapshot, and exit.
    ///
    /// The count is not telemetry: `bytes == 0` is treated as a FAILURE by the
    /// runner (see [`KopiaError::StdinProducerWroteNothing`]). Carrying it here
    /// rather than leaving each producer to check for itself keeps that decision
    /// in one place, which is the same reason this is an enum and not a `bool`.
    Commit {
        /// Bytes the producer moved into kopia's stdin.
        bytes: u64,
    },
    /// The producer did not finish successfully. Kill kopia with stdin still open so
    /// it never writes a manifest — no partial snapshot is left behind.
    Abort,
}

/// The writer a stdin producer is handed: kopia's stdin, with the ability to
/// CLOSE it removed.
///
/// The runner's ownership of that pipe IS the safety property. kopia finalizes
/// the snapshot when — and only when — stdin reaches EOF, so whoever can close
/// the pipe decides whether the snapshot commits. A producer that called
/// `shutdown()` on a bare `ChildStdin` would hand kopia EOF while the runner
/// still believed it held the commit point, and a subsequent
/// [`StdinOutcome::Abort`] would then arrive too late: the kill would land on a
/// kopia that had already written a manifest for a TRUNCATED dump.
///
/// No producer in this repository does that. This type means none ever can —
/// which is the difference between a bad state being untaken and being
/// unrepresentable.
///
/// [`tokio::io::AsyncWrite`] is implemented so `tokio::io::copy` still works (the
/// pipe-to-pipe transfer must stay constant-memory and must never buffer the
/// user's dump), but `poll_shutdown` is a deliberate NO-OP: it reports success
/// without touching the pipe, so `AsyncWriteExt::shutdown()` cannot reach it
/// either.
pub struct StdinWriter<'a>(pub(super) &'a mut tokio::process::ChildStdin);

impl tokio::io::AsyncWrite for StdinWriter<'_> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut *self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_flush(cx)
    }

    /// Deliberately does NOT close the pipe. Closing it is the COMMIT decision,
    /// and it belongs to the runner alone — see the type's own documentation.
    /// Reports success so a producer that flushes-and-shuts-down (the idiomatic
    /// end of a `tokio::io::copy` pipeline) is not made to look like a failure.
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// What the runner does with a `feed` result: commit the snapshot, or abort it.
///
/// Separated from [`StdinOutcome`] because they answer different questions.
/// `StdinOutcome` is what the PRODUCER reports; this is what the RUNNER decides,
/// and the two differ in exactly one case that matters — a producer that reported
/// success having written zero bytes.
#[derive(Debug)]
pub(super) enum FedVerdict {
    /// Close the writer and let kopia finalize.
    Commit {
        /// Bytes the producer moved (logged; the emptiness decision already happened).
        bytes: u64,
    },
    /// Kill kopia with stdin still open, then fail with this reason's error.
    Abort(AbortReason),
}

/// Why a stdin-fed run is being aborted. Carries everything needed to build the
/// error EXCEPT kopia's stderr, which is only available after the kill.
#[derive(Debug)]
pub(super) enum AbortReason {
    /// The producer reported failure ([`StdinOutcome::Abort`]).
    ProducerFailed,
    /// The producer reported success but wrote NOTHING.
    WroteNothing,
    /// The producer's own error, returned verbatim.
    ProducerError(KopiaError),
}

impl AbortReason {
    /// The error this abort returns, given the drained kopia stderr.
    pub(super) fn into_error(self, args: String, stderr: &str) -> KopiaError {
        match self {
            AbortReason::ProducerFailed => KopiaError::StdinProducerFailed {
                detail: "the stdin producer failed, so nothing was saved".to_string(),
                stderr_tail: tail_lines(stderr),
            },
            AbortReason::WroteNothing => KopiaError::StdinProducerWroteNothing {
                args,
                stderr_tail: tail_lines(stderr),
            },
            // The producer's error is the diagnosis; kopia's stderr would only
            // describe the kill we just performed.
            AbortReason::ProducerError(e) => e,
        }
    }
}

/// Turn a `feed` result into the runner's lifecycle decision. **Pure** and
/// exhaustive, so the "an empty dump is a failure" rule lives in exactly one
/// place and is unit-testable without spawning kopia.
///
/// The zero-byte arm is the deliberate one. A producer that exited 0 having
/// written nothing almost certainly failed, and its exit status cannot be trusted
/// to say so: `pg_dump` exits 0 against an instance whose credentials see no
/// databases, `mysqldump` exits 0 with empty grants, and `sh -c 'a | b'` reports
/// only `b`'s status. Committing would put a zero-byte "restore point" into the
/// repository that retention keeps and a restore would write over a live database
/// with.
pub(super) fn classify_fed(fed: Result<StdinOutcome, KopiaError>) -> FedVerdict {
    match fed {
        Ok(StdinOutcome::Commit { bytes: 0 }) => FedVerdict::Abort(AbortReason::WroteNothing),
        Ok(StdinOutcome::Commit { bytes }) => FedVerdict::Commit { bytes },
        Ok(StdinOutcome::Abort) => FedVerdict::Abort(AbortReason::ProducerFailed),
        Err(e) => FedVerdict::Abort(AbortReason::ProducerError(e)),
    }
}

/// The background stdout/stderr drains for a stdin-fed run.
///
/// Spawned as TASKS, not awaited alongside `feed` in a `join!`. Draining to EOF
/// only completes when kopia EXITS, and kopia cannot exit until stdin closes —
/// which happens after `feed` returns. Awaiting both together therefore
/// deadlocks: `feed` finishes writing, the drain waits for an exit that waits for
/// the close that waits for the drain. Spawning keeps the pipes flowing (so
/// kopia's progress chatter never blocks its stdin read) while leaving the
/// close/kill decision to the runner.
struct StdioDrains {
    out: tokio::task::JoinHandle<String>,
    err: tokio::task::JoinHandle<String>,
}

impl StdioDrains {
    /// Take `child`'s stdout/stderr pipes and start draining both.
    ///
    /// stderr goes through [`drain_stderr_logged`] like every other runner; its
    /// io error is swallowed here (`unwrap_or_default`), because a lost
    /// diagnostic must never fail a committed snapshot.
    fn spawn(child: &mut tokio::process::Child) -> Self {
        fn drain(pipe: Option<impl AsyncReadExt + Unpin + Send + 'static>) -> JoinHandle<String> {
            tokio::spawn(async move {
                let mut buf = String::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_string(&mut buf).await;
                }
                buf
            })
        }
        let err = child.stderr.take();
        Self {
            out: drain(child.stdout.take()),
            err: tokio::spawn(async move {
                match err {
                    Some(pipe) => drain_stderr_logged(pipe).await.unwrap_or_default(),
                    None => String::new(),
                }
            }),
        }
    }

    /// Await both drains, as `(stdout, stderr)`. A panicked drain yields an empty
    /// string rather than failing the run: the run's own outcome is authoritative,
    /// and losing a diagnostic must never turn a committed snapshot into an error.
    async fn join(self) -> (String, String) {
        let (out, err) = tokio::join!(self.out, self.err);
        (out.unwrap_or_default(), err.unwrap_or_default())
    }
}

/// Everything a stdin-fed snapshot needs except the producer itself.
///
/// A named struct rather than six positional parameters, for one specific
/// reason beyond the argument count: `source_path` and `stdin_file` are both
/// `&str` and are trivially transposable at a call site. Swapping them would
/// record the snapshot under the FILE name as its kopia source path — a silent
/// identity change, which orphans the whole history for that source and is
/// exactly the class of mistake this repo builds types to prevent.
#[derive(Debug, Clone)]
pub struct StdinSnapshot<'a> {
    /// The VIRTUAL root kopia records the artifact under, e.g.
    /// `/stream/postgres.sql`. Nothing is read from the pod's filesystem.
    pub source_path: &'a str,
    /// The single virtual file name stored inside that root, e.g.
    /// `postgres.sql`. Becomes kopia's `--stdin-file`.
    pub stdin_file: &'a str,
    /// Tags to stamp on the manifest.
    pub tags: &'a BTreeMap<String, String>,
    /// `username@hostname:path` identity to record, overriding the mover pod's
    /// ambient user/host.
    pub override_source: Option<&'a str>,
    /// `snapshot create` argv options.
    pub opts: &'a SnapshotCreateOptions,
    /// How long kopia may take to FINALIZE after the writer closes. `None` falls
    /// back to the client's `default_timeout`, then
    /// [`DEFAULT_STDIN_FINALIZE_TIMEOUT`] — never unbounded. Callers derive it
    /// from the producer's own timeout plus [`STDIN_FINALIZE_GRACE`].
    pub finalize_timeout: Option<Duration>,
}

impl KopiaClient {
    /// How long kopia gets to finalize after a stdin-fed snapshot's writer closes.
    ///
    /// `requested` (the caller's budget, derived from the producer's own timeout)
    /// wins; then this client's [`default_timeout`](Self::default_timeout); then
    /// [`DEFAULT_STDIN_FINALIZE_TIMEOUT`]. Never unbounded: the point is that a
    /// kopia wedged writing a manifest cannot pin the mover Job forever.
    fn finalize_budget(&self, requested: Option<Duration>) -> Duration {
        requested
            .or(self.default_timeout)
            .unwrap_or(DEFAULT_STDIN_FINALIZE_TIMEOUT)
    }

    /// Test-only accessor for [`Self::finalize_budget`] — the budget is the
    /// difference between "this run fails with a Timeout" and "this mover Job
    /// never ends", so it is asserted directly rather than inferred.
    #[cfg(test)]
    pub(crate) fn finalize_budget_for_test(&self, requested: Option<Duration>) -> Duration {
        self.finalize_budget(requested)
    }

    /// Run kopia with its stdin PIPED, handing the writer to `feed`.
    ///
    /// The whole point is that `feed` decides whether the run commits: kopia only
    /// finalizes when stdin hits EOF, so returning [`StdinOutcome::Commit`] (having
    /// dropped the writer) lets it finish, while [`StdinOutcome::Abort`] kills it
    /// with stdin still open so it writes nothing. See
    /// [`Self::snapshot_create_stdin_outcome_with`] for why that matters.
    ///
    /// stdout/stderr are captured as usual. `feed`'s own error is returned verbatim,
    /// after the child has been killed and reaped.
    async fn run_with_stdin<F>(
        &self,
        args: &[String],
        finalize_timeout: Option<Duration>,
        feed: F,
    ) -> Result<RawOutput, KopiaError>
    where
        F: AsyncFnOnce(&mut StdinWriter<'_>) -> Result<StdinOutcome, KopiaError>,
    {
        let display_args = args.join(" ");
        let mut cmd = self.base_command(args);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        let mut child = self.spawn_with_retry(&mut cmd).await?;
        // The RUNNER owns the writer, and `feed` only borrows it. That ownership is
        // load-bearing, not a style choice: if `feed` owned it, the writer would be
        // dropped when `feed`'s future completes — closing the pipe, giving kopia EOF,
        // and letting it COMMIT the snapshot before we ever got to inspect the
        // producer's outcome. Keeping it here is what makes `Abort` able to kill kopia
        // with stdin still open. (Caught by
        // `integration_stdin::abort_after_full_payload_leaves_no_snapshot`.)
        //
        // `kill_and_reap` FIRST on the missing-pipe path: returning there with a live
        // child and no writer leaves a kopia blocked forever on a `read(2)` of a pipe
        // nobody will ever write to or close, holding a repository session open, until
        // the mover pod is evicted. A bare `?` on a `take()` is a zombie leak.
        let mut stdin = match child.stdin.take() {
            Some(pipe) => pipe,
            None => {
                kill_and_reap(&mut child).await;
                return Err(KopiaError::Spawn {
                    binary: self.binary.display().to_string(),
                    source: std::io::Error::other("kopia stdin pipe was not created"),
                });
            }
        };
        let drains = StdioDrains::spawn(&mut child);

        // `feed` gets a `StdinWriter`, not the `ChildStdin` itself: it may write and
        // flush, but it CANNOT close the pipe, which is what keeps the commit
        // decision here. The borrow ends when `feed` returns, so the abort arms can
        // still kill the child while `stdin` is alive and drop it afterwards.
        let bytes = match classify_fed(feed(&mut StdinWriter(&mut stdin)).await) {
            // ORDER IS THE SAFETY PROPERTY: kill the child while `stdin` is still
            // alive, so kopia never reaches EOF and never writes a manifest; drop
            // the writer only afterwards. Reversing the two would let kopia commit
            // the partial snapshot in the window before the signal lands.
            FedVerdict::Abort(reason) => {
                kill_and_reap(&mut child).await;
                drop(stdin);
                let stderr = drains.join().await.1;
                return Err(reason.into_error(display_args, &stderr));
            }
            FedVerdict::Commit { bytes } => bytes,
        };

        // Close the writer NOW — this is the commit point. kopia sees EOF and
        // finalizes the manifest.
        drop(stdin);
        // BOUNDED (#451). This wait used to be `child.wait()` with no timeout at
        // all, so a kopia wedged finalizing — a hung object-store PUT of the last
        // content blob, a stalled manifest write — pinned the mover Job forever,
        // outside any `activeDeadlineSeconds` accounting and with no status to
        // explain it.
        //
        // A timeout here is honestly ambiguous: the snapshot MAY have committed
        // before we gave up. That is why it surfaces as an error and never as
        // success — this CR must not claim a manifest it cannot prove exists.
        // WHERE DISCOVERY IS ENABLED on the repository, a manifest that did land
        // is picked up by the catalog scanner as a foreign snapshot and becomes
        // governable. Where it is not, it is orphaned outside every retention
        // path (GFS is driven off `Snapshot` CRs) until a full maintenance pass
        // or a manual `kopia snapshot delete`. The budget makes this rare, not
        // impossible.
        let budget = self.finalize_budget(finalize_timeout);
        let status = match tokio::time::timeout(budget, child.wait()).await {
            Ok(res) => res.map_err(|source| KopiaError::Spawn {
                binary: self.binary.display().to_string(),
                source,
            })?,
            Err(_) => {
                kill_and_reap(&mut child).await;
                drains.join().await;
                return Err(KopiaError::Timeout {
                    args: display_args,
                    seconds: budget.as_secs(),
                });
            }
        };
        tracing::debug!(
            bytes,
            "stdin producer committed; kopia finalized the snapshot"
        );
        let (stdout, stderr) = drains.join().await;
        Ok(RawOutput {
            code: status.code(),
            stdout,
            stderr,
        })
    }

    /// Create a snapshot whose CONTENT is fed to kopia on stdin
    /// (`kopia snapshot create <root> --stdin-file <name>`), storing it as one
    /// virtual regular file inside a virtual directory at `source_path`.
    ///
    /// # Why the caller decides when to commit
    ///
    /// `feed` BORROWS kopia's `ChildStdin` for the transfer and returns [`StdinOutcome`].
    /// kopia finalizes the snapshot when — and only when — stdin reaches EOF, so
    /// **holding stdin open is what keeps the snapshot uncommitted**:
    ///
    /// * [`StdinOutcome::Commit`] — this method closes the writer, kopia sees EOF,
    ///   writes the manifest, and exits 0.
    /// * [`StdinOutcome::Abort`] — kopia is KILLED with stdin still open, so it never
    ///   writes a manifest; the repository keeps only orphan content blobs, which
    ///   maintenance reclaims.
    ///
    /// This is verified behaviour, not an assumption: with the complete payload
    /// already written but stdin still open, killing kopia 0.23.1 leaves no snapshot
    /// for that source at all. It is what lets a caller guarantee "a producer that
    /// failed can never leave a retained, restorable snapshot" with no
    /// delete-after-the-fact and no race — the commit decision happens strictly after
    /// the producer's exit status is known.
    ///
    /// `feed` must never write the streamed bytes anywhere but the writer it is given:
    /// they are the user's data (a database dump), and this crate deliberately offers
    /// no path by which they could reach a log line or an error message.
    pub async fn snapshot_create_stdin_outcome_with<F>(
        &self,
        snapshot: StdinSnapshot<'_>,
        feed: F,
    ) -> Result<SnapshotCreateOutcome, KopiaError>
    where
        F: AsyncFnOnce(&mut StdinWriter<'_>) -> Result<StdinOutcome, KopiaError>,
    {
        let args = snapshot_create_args(
            snapshot.source_path,
            Some(snapshot.stdin_file),
            snapshot.tags,
            snapshot.override_source,
            snapshot.opts,
        );
        let out = self
            .run_with_stdin(&args, snapshot.finalize_timeout, feed)
            .await?;
        if out.code != Some(0) {
            return Err(non_zero_exit(args.join(" "), out.code, &out.stderr));
        }
        // A stdin snapshot has no previous tree to compare against, so kopia's
        // `ignoreIdenticalSnapshots` shortcut cannot really apply — but decode it
        // the same way rather than mis-reporting it as an empty-output failure.
        decode_create_outcome(&out)
    }
}
