//! Byte-for-byte stdout streaming (`kopia show <object-id>`): the runner behind
//! the browse data plane and `streamExec` restores, and its sink/kopia error
//! attribution.

use std::process::Stdio;
use std::time::Duration;

use super::arg::{Arg, Redactor, display_args, plain};
use super::connected::{ReadSession, Route};
use super::output::drain_stderr_logged;
use super::process::{Runner, kill_and_reap};
use crate::error::KopiaError;
use crate::session::SessionCmd;

/// Which half of the streaming copy failed, so the error can name the right thing.
///
/// `tokio::join!`ing the sink write, kopia's stderr read and kopia's exit into one
/// `io::Error` loses the only fact that matters for diagnosis: whose pipe broke. A
/// `streamExec` restore whose consumer died reported "failed to spawn kopia binary
/// `kopia`: broken pipe" — pointing at a binary that had spawned and was streaming.
enum StreamHalves {
    /// Writing kopia's stdout to the CONSUMER failed.
    Sink(std::io::Error),
    /// Reading kopia's stderr, or reaping kopia, failed.
    Kopia(std::io::Error),
}

impl From<std::io::Error> for StreamHalves {
    fn from(e: std::io::Error) -> Self {
        // Only the `?`s inside the join arm produce this, and both are kopia-side.
        StreamHalves::Kopia(e)
    }
}

impl StreamHalves {
    fn into_kopia_error(self, binary: &std::path::Path, args: &str) -> KopiaError {
        match self {
            StreamHalves::Sink(source) => KopiaError::OutputSink {
                args: args.to_string(),
                source,
            },
            StreamHalves::Kopia(source) => KopiaError::Spawn {
                binary: binary.display().to_string(),
                source,
            },
        }
    }
}

impl<R: Route> ReadSession<R> {
    /// Stream one object's bytes out of the repository (`kopia show <object-id>`),
    /// writing them into `sink`.
    ///
    /// `object_id` addresses an entry inside a snapshot as `<rootEntryObjectId>/<name>`.
    /// Note a snapshot MANIFEST id does NOT work in that sub-path form; the root
    /// entry's object id (`rootEntry.obj` from `snapshot list --json`) does.
    ///
    /// kopia streams the object, so this is constant-memory regardless of file size,
    /// and the bytes go straight into `sink` — never buffered here, never logged,
    /// never attached to an error.
    pub async fn show_to<W>(
        &self,
        object_id: &str,
        budget: Option<Duration>,
        mut sink: W,
    ) -> Result<(), KopiaError>
    where
        W: tokio::io::AsyncWrite + Unpin + Send,
    {
        // A thin wrapper over [`Runner::run_raw_streaming`], which already does
        // exactly this for the browse data plane — byte-for-byte copy, bounded
        // stderr, the shared spawn retry. It previously had a near-duplicate of its
        // own (`run_streaming_stdout`) that skipped both the retry and any timeout,
        // so a `streamExec` restore could hang on a wedged kopia.
        //
        // `budget` is EXPLICIT rather than inherited from `default_timeout` because
        // sharing that one would give a stream restore a second, invisible bound: the
        // mover derives `default_timeout` from `spec.options.operationTimeout`, so a
        // user who set that for unrelated reasons would see a large stream restore
        // fail with a `Timeout` naming kopia's argv — pointing at a knob that has
        // nothing to do with the restore. The stream caller passes the CONSUMER's own
        // `workloadExec.timeout` instead, and translates the expiry into a message
        // naming that field. `None` falls back to `default_timeout`.
        let args: Vec<String> = vec!["show".into(), object_id.to_string()];
        self.runner()
            .run_raw_streaming(&plain(&args), budget, &mut sink)
            .await
            .map(|_| ())
    }

    /// Run one browse command and stream its stdout **byte-for-byte** into `sink`,
    /// returning the byte count. Bounded by the client's `default_timeout`.
    ///
    /// [`SessionCmd`] is closed and every variant only reads, which is what keeps
    /// arbitrary argv away from a session.
    pub async fn stream_session_cmd(
        &self,
        cmd: &SessionCmd,
        sink: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<u64, KopiaError> {
        // argv[0] is the binary, which the runner already holds.
        let args = plain(&cmd.argv("kopia")[1..]);
        self.runner().run_raw_streaming(&args, None, sink).await
    }
}

impl Runner {
    /// Run kopia with `args` and stream stdout **byte-for-byte** into `sink`
    /// (no line splitting, no UTF-8 assumption), returning the byte count on a
    /// zero exit. This is the file-content path for `kopia show <file-oid>`
    /// (the browse data-plane's `cat`/`download`), where stdout is the raw
    /// object bytes — buffering it whole or splitting it into lines would
    /// corrupt/clamp arbitrarily large binary files.
    ///
    /// stderr is accumulated like every other invocation; a non-zero exit
    /// yields [`KopiaError::NonZeroExit`] with the stderr tail. NOTE: bytes
    /// already streamed before a late failure have reached the sink — callers
    /// writing to a file should verify the count and discard partial output on
    /// error (kopia's `show` either streams the object or fails up front, so in
    /// practice a failure produces no payload).
    ///
    /// `budget` is an EXPLICIT bound that overrides this client's `default_timeout`.
    /// It exists because two callers want different bounds over the same mechanics:
    /// the browse data plane is happy with the client-wide
    /// `spec.options.operationTimeout`, while a `streamExec` restore must be
    /// bounded by the consumer command's own `workloadExec.timeout` so an expiry
    /// names the field the user actually set. `None` keeps `default_timeout`.
    async fn run_raw_streaming(
        &self,
        args: &[Arg],
        budget: Option<Duration>,
        sink: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<u64, KopiaError> {
        let shown_args = display_args(args);
        let mut cmd = self.base_command(args);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let mut child = self.spawn_with_retry(&mut cmd).await?;
        let mut stdout_pipe = child.stdout.take().expect("stdout piped");
        let stderr_pipe = child.stderr.take().expect("stderr piped");

        let copy_out = tokio::io::copy(&mut stdout_pipe, sink);
        let read_err = drain_stderr_logged(stderr_pipe, Redactor::for_args(args));
        // The three halves are NOT interchangeable, so they do not share one error.
        // `copied` is a write to the CONSUMER's sink; `err`/`status` are kopia's own
        // stderr and exit. Collapsing them into one `io::Error` is what made a
        // `streamExec` restore whose consumer pipe broke report "failed to spawn
        // kopia binary `kopia`: broken pipe" — blaming a binary that had spawned
        // and was streaming. `StreamHalves` keeps the attribution.
        let wait_with_io = async {
            let (copied, err, status) = tokio::join!(copy_out, read_err, child.wait());
            match copied {
                Ok(bytes) => Ok::<_, StreamHalves>((bytes, err?, status?)),
                Err(source) => Err(StreamHalves::Sink(source)),
            }
        };

        let attribute = |h: StreamHalves| h.into_kopia_error(&self.binary, &shown_args);
        let (bytes, stderr, status) = match budget.or(self.default_timeout) {
            Some(t) => match tokio::time::timeout(t, wait_with_io).await {
                Ok(res) => res.map_err(attribute)?,
                Err(_) => {
                    kill_and_reap(&mut child).await;
                    return Err(KopiaError::Timeout {
                        args: shown_args,
                        seconds: t.as_secs(),
                    });
                }
            },
            None => wait_with_io.await.map_err(attribute)?,
        };

        if status.code() == Some(0) {
            Ok(bytes)
        } else {
            Err(self.non_zero_exit(args, status.code(), &stderr))
        }
    }
}
