//! A background `kubectl port-forward` on a port the KERNEL picks, proven to
//! reach the server the scenario meant.
//!
//! A scenario that reads a backend from the workstation (the CLI's `--local`
//! transport) needs the in-cluster server on a host port. Three things about
//! that go wrong quietly, and each is closed here:
//!
//! - **A fixed host port collides.** `9100` is `node_exporter`'s default; on a
//!   host that runs one, `kubectl` cannot bind. The forward therefore asks for
//!   port `0` (`:<remote>`) and reads the port `kubectl` reports — no fixed
//!   number, and no bind-then-release race either.
//! - **A forward that dies says so only on stderr.** The child's stderr is
//!   captured and quoted in every failure, and a child that has exited ends
//!   the wait at once instead of running out a timeout.
//! - **"Something accepts TCP" is not "the forward is up".** With the port
//!   taken by another process, a bare connect succeeds against THAT process,
//!   and the scenario then fails minutes later inside kopia with "repository
//!   not initialized". Readiness is an HTTP health request whose answer must
//!   identify the server ([`is_minio_health_response`]).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};

/// How long `kubectl` gets to report the port it bound.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Pause between readiness probes.
const PROBE_INTERVAL: Duration = Duration::from_millis(250);
/// Connect/read/write bound for one readiness probe.
const PROBE_IO_TIMEOUT: Duration = Duration::from_secs(2);
/// MinIO's unauthenticated liveness endpoint.
const MINIO_HEALTH_PATH: &str = "/minio/health/live";

/// The local port in one line of `kubectl port-forward` output
/// (`Forwarding from 127.0.0.1:37367 -> 9000`, or the `[::1]` form). `None`
/// for any other line. Pure.
pub fn parse_forwarded_port(line: &str) -> Option<u16> {
    let rest = line.trim().strip_prefix("Forwarding from ")?;
    let (local, _remote) = rest.split_once(" -> ")?;
    let (_host, port) = local.rsplit_once(':')?;
    port.parse().ok()
}

/// Whether `response` (a raw HTTP/1.x response) is a healthy MinIO answering
/// its health endpoint: status `200` AND a `Server: MinIO` header. Any other
/// listener on the port — the reason this check exists — fails one or both.
/// Pure.
pub fn is_minio_health_response(response: &str) -> bool {
    // Headers only: a body may contain anything.
    let head = response.split("\r\n\r\n").next().unwrap_or_default();
    let mut lines = head.lines();
    let Some(status_line) = lines.next() else {
        return false;
    };
    let mut status = status_line.split_whitespace();
    let is_200 =
        status.next().is_some_and(|v| v.starts_with("HTTP/1.")) && status.next() == Some("200");
    let is_minio = lines.any(|l| {
        l.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("server")
                && value.to_ascii_lowercase().contains("minio")
        })
    });
    is_200 && is_minio
}

/// One health request against `127.0.0.1:port`; `true` only for a healthy
/// MinIO. Every failure (refused, timed out, another server) is `false` — the
/// caller polls.
pub fn probe_minio(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, PROBE_IO_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(PROBE_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_IO_TIMEOUT));
    let request = format!(
        "GET {MINIO_HEALTH_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    // The head is all that is judged; bound the read so a chatty non-MinIO
    // listener cannot stall the probe.
    let mut response = Vec::new();
    let _ = stream.take(8192).read_to_end(&mut response);
    is_minio_health_response(&String::from_utf8_lossy(&response))
}

/// A running port-forward, killed on drop.
pub struct PortForward {
    child: Child,
    local_port: u16,
    /// What is being forwarded, for messages (e.g. `svc/minio`).
    target: String,
    /// Collects the child's stderr; joined when the child has exited.
    stderr: Option<JoinHandle<String>>,
}

impl Drop for PortForward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PortForward {
    /// Forward a kernel-chosen local port to `remote` on `target` (e.g.
    /// `svc/minio`) in `namespace`, using the `kubectl` on PATH and the
    /// kubeconfig inherited from the environment (the harness pins it).
    ///
    /// # Errors
    ///
    /// When `kubectl` cannot be spawned, exits before reporting a forward, or
    /// reports none in time. The message quotes the child's stderr.
    pub fn kubectl(namespace: &str, target: &str, remote: u16) -> anyhow::Result<PortForward> {
        let mut cmd = Command::new("kubectl");
        // `:<remote>` = local port 0: kubectl binds a free port and prints it.
        cmd.args([
            "-n",
            namespace,
            "port-forward",
            target,
            &format!(":{remote}"),
        ]);
        PortForward::spawn(cmd, target)
    }

    /// Run `cmd` as a port-forward and wait for the `Forwarding from …` line
    /// that names its local port. `kubectl` in production; a stand-in command
    /// in the hermetic tests.
    ///
    /// # Errors
    ///
    /// See [`PortForward::kubectl`].
    pub fn spawn(mut cmd: Command, target: &str) -> anyhow::Result<PortForward> {
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "could not spawn the port-forward to {target} ({cmd:?}); kubectl must be on \
                     PATH — run the e2e through `mise run //crates/e2e:run`, which provides it"
                )
            })?;
        let stdout = child.stdout.take().expect("stdout was piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr was piped");
        let stderr = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr_pipe.read_to_string(&mut text);
            text
        });
        // Report the first forwarded port, then keep draining: kubectl logs a
        // line per connection, and a full pipe would block it.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut announced = false;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if !announced && let Some(port) = parse_forwarded_port(&line) {
                    announced = tx.send(port).is_ok();
                }
            }
        });
        let mut forward = PortForward {
            child,
            local_port: 0,
            target: target.to_string(),
            stderr: Some(stderr),
        };
        match rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(port) => {
                forward.local_port = port;
                Ok(forward)
            }
            // stdout closed without a forward line: the child is gone.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let status = forward.child.wait();
                let said = forward.child_stderr();
                Err(anyhow!(
                    "the port-forward to {target} exited before it forwarded anything \
                     (status: {status:?}). It said: {said}"
                ))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(anyhow!(
                "the port-forward to {target} reported no local port within \
                 {STARTUP_TIMEOUT:?}; check that {target} exists and has a ready endpoint"
            )),
        }
    }

    /// The local port the forward listens on (`127.0.0.1` and `[::1]`).
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Block until a healthy MinIO answers through the forward.
    ///
    /// # Errors
    ///
    /// At once when the forward has exited (quoting its stderr); after
    /// `timeout` when the port never answers as MinIO.
    pub fn wait_for_minio(&mut self, timeout: Duration) -> anyhow::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().context("poll the port-forward")? {
                let said = self.child_stderr();
                bail!(
                    "the port-forward to {} exited ({status}) before MinIO answered on \
                     127.0.0.1:{}. It said: {said}",
                    self.target,
                    self.local_port
                );
            }
            if probe_minio(self.local_port) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "127.0.0.1:{} (the port-forward to {}) never answered as MinIO on \
                     {MINIO_HEALTH_PATH} within {timeout:?}; the forward is still running, so \
                     check that the MinIO pod behind {} is Ready",
                    self.local_port,
                    self.target,
                    self.target
                );
            }
            std::thread::sleep(PROBE_INTERVAL);
        }
    }

    /// Everything the EXITED child wrote to stderr. Only call once the child
    /// has exited — the collector thread ends when the pipe closes.
    fn child_stderr(&mut self) -> String {
        let text = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        match text.trim() {
            "" => "(nothing on stderr)".to_string(),
            said => said.to_string(),
        }
    }
}

#[cfg(test)]
mod tests;
