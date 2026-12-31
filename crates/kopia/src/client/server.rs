//! `kopia server start` (the web UI): its typed spec, the `exec` that hands the
//! PID to kopia, and the pure argv builder.

use super::DirectReadClient;
use super::arg::{Arg, plain};
use crate::error::KopiaError;

/// UI authentication mode for `kopia server start`. Controller-agnostic mirror of
/// the api crate's `ServerAuth` (this crate has no kube dependency).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerAuthMode {
    /// Require a UI login. `username` goes on argv; the password is supplied
    /// separately to [`DirectReadClient::server_start`] (it is never baked into the pure
    /// arg builder, nor into a ConfigMap).
    Password {
        /// HTTP basic-auth username for the UI (`--server-username`).
        username: String,
    },
    /// No UI authentication (`--without-password`). kopia requires `--insecure`
    /// alongside it, which [`server_start_args`] always emits.
    None,
}

impl ServerAuthMode {
    /// Stable discriminant for logging.
    pub fn kind_str(&self) -> &'static str {
        match self {
            ServerAuthMode::Password { .. } => "password",
            ServerAuthMode::None => "none",
        }
    }
}

/// A typed description of how to run `kopia server start` (the web UI).
///
/// ## Why this is its own non-returning path (not `run_ok`)
///
/// `server start` is a long-running process that never exits on success, so the
/// `run_ok`/`run_json` "spawn, read to EOF, wait for exit code" pattern would hang
/// forever. [`DirectReadClient::server_start`] instead `exec`s the binary so kopia takes
/// over this PID and receives `SIGTERM` directly from the kubelet on pod shutdown.
///
/// ## TLS and auth
///
/// The server always runs with `--insecure` (no in-pod TLS): TLS is terminated by
/// the user's ingress and the Service speaks plain HTTP. `--insecure` is kopia's
/// *no-TLS* switch — it is required in every mode, and is **not** the no-auth knob
/// (that is `--without-password`, selected by [`ServerAuthMode::None`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStartSpec {
    /// Listen address — must be non-loopback (e.g. `0.0.0.0:51515`) to be reachable
    /// through a Service.
    pub address: String,
    /// UI authentication mode.
    pub auth: ServerAuthMode,
    /// Serve the embedded HTML UI (`--ui`). Defaults to enabled.
    pub ui: bool,
}

impl Default for ServerStartSpec {
    fn default() -> Self {
        Self {
            address: "0.0.0.0:51515".to_string(),
            auth: ServerAuthMode::None,
            ui: true,
        }
    }
}

/// Whether the served repository can be written is decided by its connection, whose
/// `--readonly` bit the server reads from the kopia config, not by this session's type.
impl DirectReadClient {
    /// Run `kopia server start`, **replacing this process** with kopia via `exec`.
    ///
    /// On success this never returns (kopia takes over the PID and runs until it is
    /// signalled). It returns a [`KopiaError`] only if `exec` itself fails (e.g. the
    /// binary is missing). The session proves that the repository is
    /// connected; the server reads the connection from the kopia config file.
    ///
    /// `password` is the UI password for [`ServerAuthMode::Password`]; it is appended
    /// to argv **here**, inside the server pod, so it never reaches the controller,
    /// a ConfigMap, or the pure [`server_start_args`] builder. For
    /// [`ServerAuthMode::None`] it is ignored.
    ///
    /// The password is redacted only in what this crate prints. After the `exec` it is
    /// on kopia's command line, where the pod's process list shows it, and kopia writes
    /// to the pod's log directly: if it rejects the argument and quotes it, the password
    /// is in that log.
    #[cfg(unix)]
    pub fn server_start(&self, spec: &ServerStartSpec, password: Option<&str>) -> KopiaError {
        use std::os::unix::process::CommandExt;

        let mut args = plain(&server_start_args(spec));
        if let ServerAuthMode::Password { .. } = &spec.auth
            && let Some(pw) = password
        {
            args.push(Arg::Plain("--server-password".into()));
            args.push(Arg::Secret(pw.into()));
        }

        // Same env/argv policy as every other invocation (see `std_command`).
        let mut cmd = self.runner().std_command(&args);

        // exec(2) replaces the current image. It returns ONLY on failure.
        let source = cmd.exec();
        KopiaError::Spawn {
            binary: self.runner().binary.display().to_string(),
            source,
        }
    }
}

/// Build the args for `kopia server start` (everything except the secret password,
/// which [`DirectReadClient::server_start`] appends at exec time). Pure and unit-testable.
///
/// Always emits `--insecure` (no in-pod TLS; the user's ingress terminates TLS).
/// [`ServerAuthMode::Password`] emits `--server-username`; [`ServerAuthMode::None`]
/// emits `--without-password`.
pub(super) fn server_start_args(spec: &ServerStartSpec) -> Vec<String> {
    let mut args = vec![
        "server".into(),
        "start".into(),
        "--address".into(),
        spec.address.clone(),
        // No in-pod TLS — this is kopia's *no-TLS* switch, required in every mode.
        "--insecure".into(),
    ];
    if spec.ui {
        args.push("--ui".into());
    }
    match &spec.auth {
        ServerAuthMode::Password { username } => {
            args.push("--server-username".into());
            args.push(username.clone());
        }
        ServerAuthMode::None => {
            args.push("--without-password".into());
            // kopia 0.23+ refuses to bind a non-loopback address with
            // `--insecure --without-password` unless this escape hatch is set
            // (it is exactly the "exposed unauthenticated server" the project gates
            // behind `acknowledgeInsecure`). We always bind `0.0.0.0` so the Service
            // can reach the server, so the flag is required here.
            args.push("--allow-extremely-dangerous-unauthenticated-server-on-the-network".into());
        }
    }
    args
}
