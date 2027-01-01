//! Process plumbing every client and session shares, as [`Runner`]: the `kopia` command
//! with its env/argv policy, the spawn retry, the capture-everything runner, and the
//! zero-exit / JSON-parsing wrappers on top of it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::arg::{Arg, Redactor, display_args, plain};
use super::connected::Endpoint;
use super::output::{StderrLog, drain_stderr, extract_json};
use super::{EnvVars, RawOutput};
use crate::error::{KopiaError, tail_lines};

/// SIGKILL a timed-out kopia child AND reap it (`Child::kill()` = `start_kill` +
/// `wait`), so a hung backend leaves no zombie for tokio's best-effort orphan
/// reaper. Best-effort: a kill/wait failure cannot improve on the Timeout being
/// returned, so it is only logged.
pub(super) async fn kill_and_reap(child: &mut tokio::process::Child) {
    if let Err(e) = child.kill().await {
        tracing::debug!(error = %e, "could not kill/reap a timed-out kopia child");
    }
}

/// Runs the kopia binary with one fixed environment. The unconnected
/// [`KopiaClient`](super::KopiaClient) and every session own one, so a session cannot
/// drift from the environment its connection was made with.
#[derive(Debug, Clone)]
pub(super) struct Runner {
    pub(super) binary: PathBuf,
    pub(super) common_env: EnvVars,
    pub(super) common_env_remove: BTreeSet<String>,
    pub(super) common_args: Vec<String>,
    pub(super) default_timeout: Option<Duration>,
    pub(super) endpoint: Endpoint,
}

impl Runner {
    /// This runner, reading kopia's errors as they come from `endpoint`.
    pub(super) fn at(&self, endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            ..self.clone()
        }
    }

    /// The error for a kopia run that did not exit 0. See [`super::output::non_zero_exit`].
    pub(super) fn non_zero_exit(
        &self,
        args: &[Arg],
        code: Option<i32>,
        stderr: &str,
    ) -> KopiaError {
        super::output::non_zero_exit(display_args(args), code, stderr, self.endpoint)
    }

    /// The `kopia` [`Command`] with this client's environment and common args
    /// applied, and NO stdio configured yet — every runner sets its own.
    ///
    /// Extracted so the streaming runners share exactly the environment the
    /// ordinary one uses: a stdin-fed snapshot that silently missed
    /// `common_env`/`common_args` would connect to a different repository, or skip
    /// `--no-check-for-updates`, in a way no test would obviously catch.
    pub(super) fn base_command(&self, args: &[Arg]) -> Command {
        Command::from(self.std_command(args))
    }

    /// The env/argv policy behind [`Self::base_command`], as a
    /// [`std::process::Command`]. `server_start` `exec`s this directly, so the
    /// long-lived, credential-carrying server pod can never drift from the
    /// policy every other invocation uses.
    pub(super) fn std_command(&self, args: &[Arg]) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.binary);
        // Do not inherit the ambient environment's KOPIA_* unless the caller
        // set it explicitly; but we *do* inherit PATH etc. by default, which is
        // fine. We only override what common_env specifies.
        for (k, v) in &self.common_env.0 {
            cmd.env(k, v);
        }
        // Builder-recorded unsets (env_remove) are applied after common_env,
        // so a key both set and removed ends up unset.
        for k in &self.common_env_remove {
            cmd.env_remove(k);
        }
        cmd.args(args.iter().map(Arg::expose));
        // Append common args (e.g. --no-check-for-updates) after the subcommand
        // tokens the caller passed.
        cmd.args(&self.common_args);
        cmd
    }

    /// Spawn `cmd`, retrying the transient fork/exec errnos.
    ///
    /// ETXTBSY (26) and EAGAIN (11) are not "the binary is wrong" failures —
    /// they are races: ETXTBSY appears when another thread in a multithreaded
    /// process forks-for-exec while the target file still has a writable fd open
    /// elsewhere (the classic fork/exec race), and EAGAIN appears under fork
    /// pressure on a busy node. A real bad-binary error (ENOENT, EACCES) is
    /// returned immediately. Retries are quick and capped.
    ///
    /// Shared by EVERY runner. The stdin and raw-streaming runners each carried
    /// their own copy (or, in the stdin runner's case, no retry at all), which is
    /// exactly the kind of divergence that shows up as a rare parallel-test flake
    /// on one machine and nowhere else.
    pub(super) async fn spawn_with_retry(
        &self,
        cmd: &mut Command,
    ) -> Result<tokio::process::Child, KopiaError> {
        let mut attempt = 0u32;
        loop {
            match cmd.spawn() {
                Ok(c) => return Ok(c),
                Err(e) if matches!(e.raw_os_error(), Some(26) | Some(11)) && attempt < 10 => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(source) => {
                    return Err(KopiaError::Spawn {
                        binary: self.binary.display().to_string(),
                        source,
                    });
                }
            }
        }
    }

    /// Run kopia with the given subcommand args, returning raw output. Applies
    /// `common_env` and inserts `common_args` immediately after the subcommand,
    /// plus a per-invocation environment overlay (`Some(value)` sets a variable,
    /// `None` **unsets** an otherwise-inherited one — pass an empty map for the
    /// common case). stdout and stderr are fully captured. Honors the default
    /// timeout if set. Used by the replication mover
    /// to point `kopia repository sync-to` at the *destination* backend's
    /// credentials (remapped from their `KOPIUR_DEST_`-prefixed copies) while
    /// clearing any source credential the destination does not set, so a stale
    /// source `AWS_SESSION_TOKEN` (etc.) cannot leak into the destination auth.
    pub(super) async fn run_with_env(
        &self,
        args: &[Arg],
        env_overlay: &BTreeMap<String, Option<String>>,
    ) -> Result<RawOutput, KopiaError> {
        self.run_logged(args, env_overlay, StderrLog::Debug).await
    }

    /// [`Self::run_with_env`] with a choice of how kopia's stderr is logged.
    pub(super) async fn run_logged(
        &self,
        args: &[Arg],
        env_overlay: &BTreeMap<String, Option<String>>,
        stderr_log: StderrLog,
    ) -> Result<RawOutput, KopiaError> {
        let shown_args = display_args(args);
        let mut cmd = self.base_command(args);
        // Per-invocation overlay wins over both the inherited env and common_env.
        for (k, v) in env_overlay {
            match v {
                Some(value) => cmd.env(k, value),
                None => cmd.env_remove(k),
            };
        }
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let mut child = self.spawn_with_retry(&mut cmd).await?;

        // Take the pipes so we can read both concurrently without deadlocking
        // on a full pipe buffer.
        let mut stdout_pipe = child.stdout.take().expect("stdout piped");
        let stderr_pipe = child.stderr.take().expect("stderr piped");

        let read_out = async {
            let mut buf = String::new();
            stdout_pipe.read_to_string(&mut buf).await.map(|_| buf)
        };
        let read_err = drain_stderr(stderr_pipe, stderr_log, Redactor::for_args(args));

        let wait_with_io = async {
            let (out, err, status) = tokio::join!(read_out, read_err, child.wait());
            Ok::<_, std::io::Error>((out?, err?, status?))
        };

        let (stdout, stderr, status) = match self.default_timeout {
            Some(t) => match tokio::time::timeout(t, wait_with_io).await {
                Ok(res) => res.map_err(|source| KopiaError::Spawn {
                    binary: self.binary.display().to_string(),
                    source,
                })?,
                Err(_) => {
                    kill_and_reap(&mut child).await;
                    return Err(KopiaError::Timeout {
                        args: shown_args,
                        seconds: t.as_secs(),
                    });
                }
            },
            None => wait_with_io.await.map_err(|source| KopiaError::Spawn {
                binary: self.binary.display().to_string(),
                source,
            })?,
        };

        Ok(RawOutput {
            code: status.code(),
            stdout,
            stderr,
        })
    }

    /// Run kopia and require a zero exit code, returning stdout. On a non-zero
    /// exit, builds a structured [`KopiaError::NonZeroExit`] with the stderr
    /// tail and a best-effort error class.
    pub(super) async fn run_ok(&self, args: &[String]) -> Result<String, KopiaError> {
        self.run_ok_with_env(args, &BTreeMap::new()).await
    }

    /// [`Self::run_ok`] with a per-invocation environment overlay (see
    /// [`Self::run_with_env`]).
    pub(super) async fn run_ok_with_env(
        &self,
        args: &[String],
        env_overlay: &BTreeMap<String, Option<String>>,
    ) -> Result<String, KopiaError> {
        self.run_ok_full(&plain(args), env_overlay)
            .await
            .map(|o| o.stdout)
    }

    /// [`Self::run_ok_with_env`] keeping **stderr on success**.
    ///
    /// The plain `run_ok` shape — `Ok(out.stdout)`, dropping `out.stderr` —
    /// made a whole class of failure undiagnosable: kopia can exit **0**,
    /// print nothing on stdout, and explain itself only on stderr. That is
    /// exactly what `snapshot create` does when its retention policy has
    /// `ignoreIdenticalSnapshots` on and nothing changed, and it surfaced as
    /// `no JSON output found on stdout (class Unknown)` with no reason
    /// attached anywhere (#351).
    ///
    /// Callers that genuinely only want stdout keep using `run_ok`; the two
    /// that need to reason about a silent success use this.
    pub(super) async fn run_ok_full(
        &self,
        args: &[Arg],
        env_overlay: &BTreeMap<String, Option<String>>,
    ) -> Result<RawOutput, KopiaError> {
        let out = self.run_with_env(args, env_overlay).await?;
        if out.code == Some(0) {
            Ok(out)
        } else {
            Err(self.non_zero_exit(args, out.code, &out.stderr))
        }
    }

    /// Run kopia, require success, and parse the trailing JSON value on stdout
    /// into `T`. Kopia prints the result as the *last* JSON value on stdout
    /// (progress goes to stderr), so we parse from the first `{`/`[`.
    ///
    /// An empty stdout carries kopia's stderr tail into the error, so
    /// "kopia said nothing" is never again indistinguishable from "kopia said
    /// why, and we threw it away" (#351).
    pub(super) async fn run_json<T: DeserializeOwned>(
        &self,
        args: &[String],
        context: &str,
    ) -> Result<T, KopiaError> {
        self.run_json_with_env(args, &BTreeMap::new(), context)
            .await
    }

    /// [`Self::run_json`] with a per-invocation environment overlay (see
    /// [`Self::run_with_env`]).
    pub(super) async fn run_json_with_env<T: DeserializeOwned>(
        &self,
        args: &[String],
        env_overlay: &BTreeMap<String, Option<String>>,
        context: &str,
    ) -> Result<T, KopiaError> {
        let out = self.run_ok_full(&plain(args), env_overlay).await?;
        let json = extract_json(&out.stdout).ok_or_else(|| KopiaError::EmptyOutput {
            context: context.to_string(),
            stderr_tail: tail_lines(&out.stderr),
        })?;
        serde_json::from_str::<T>(json).map_err(|source| KopiaError::Json {
            context: context.to_string(),
            source,
        })
    }
}
