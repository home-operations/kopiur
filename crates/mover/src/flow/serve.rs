//! `kopiur-mover serve`: connect the repository, then `exec` `kopia server start`.

use std::path::PathBuf;

use kopiur_kopia::{DirectClient, DirectReadClient, KopiaClient};
use tracing::{error, info};

use kopiur_mover::error::{Result, SpecError};
use kopiur_mover::serve::ServerWorkSpec;

use crate::base_client_builder;

/// The `serve` entrypoint: connect the repository, then `exec` `kopia server start`.
///
/// On success `exec` replaces this process with kopia, so this never returns; it
/// returns a non-zero `ExitCode` only if loading/connecting/exec fails.
pub(crate) fn run_serve(
    spec_arg: Option<PathBuf>,
    kopia_binary: Option<&str>,
) -> std::process::ExitCode {
    let _telemetry = match kopiur_telemetry::init_tracing("kopiur-mover") {
        Ok(t) => t,
        Err(e) => {
            eprintln!("failed to init tracing: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let _ = rustls::crypto::ring::default_provider().install_default();
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");

    let Some(spec) = load_and_log_server_spec(spec_arg) else {
        return std::process::ExitCode::FAILURE;
    };

    let client = base_client_builder(kopia_binary, None).build();

    let Some(session) = connect_before_serve(runtime, &client, &spec) else {
        return std::process::ExitCode::FAILURE;
    };

    let password = std::env::var(kopiur_mover::env::SERVER_PASSWORD).ok();
    info!("starting kopia server (exec)");
    // Returns ONLY on exec failure.
    let err = session.server_start(&spec.to_start_spec(), password.as_deref());
    error!(error = %err, "exec kopia server start failed");
    std::process::ExitCode::FAILURE
}

/// Locate + parse the server work spec and log what was loaded; `None` (after
/// logging the error) when it cannot be loaded.
fn load_and_log_server_spec(spec_arg: Option<PathBuf>) -> Option<ServerWorkSpec> {
    let spec = match server_spec_path(spec_arg).and_then(|p| load_server_spec(&p)) {
        Ok(s) => s,
        Err(e) => {
            error!(error = %e, "loading server work spec");
            return None;
        }
    };
    info!(
        repository = spec.repository.kind_str(),
        port = spec.listen_port,
        auth = spec.auth.kind_str(),
        read_only = spec.read_only,
        "loaded server work spec"
    );
    Some(spec)
}

/// Connect the repository the server will serve, on `runtime`, then drop the
/// runtime. `None` (after logging) when the connect failed.
fn connect_before_serve(
    runtime: tokio::runtime::Runtime,
    client: &KopiaClient,
    spec: &ServerWorkSpec,
) -> Option<DirectReadClient> {
    // Connect to the repository first (short, idempotent) so the server can read
    // the connected repo from the kopia config file. Cache tuning is inherited from
    // the pod environment (KOPIA_CACHE_DIRECTORY), so the default is correct here.
    //
    // When `read_only` is set, connect with `--readonly`: the read-only bit persists in
    // the kopia config, so the long-lived `server start` that follows (and everything the
    // UI does through it) is structurally unable to mutate the repository. kopia 0.23 has
    // no server-level read-only flag, so this connection-level bit is the mechanism.
    let cache = kopiur_kopia::CacheTuning::default();
    let connect_spec = spec.repository.to_connect_spec();
    let connect = if spec.read_only {
        runtime.block_on(client.repository_connect_readonly(&connect_spec, cache))
    } else {
        runtime
            .block_on(client.repository_connect(&connect_spec, cache))
            .map(DirectClient::into_read)
    };
    let session = match connect {
        Ok(session) => session,
        Err(e) => {
            error!(error = %e, read_only = spec.read_only, "repository connect failed before server start");
            return None;
        }
    };
    // Drop the tokio runtime before exec — kopia takes over this process entirely.
    drop(runtime);
    Some(session)
}

/// Locate the server work spec: `mover serve <path>` arg, else
/// [`env::SERVER_SPEC_PATH`]. The env fallback is deliberately manual (not
/// clap `#[arg(env)]`) — see [`kopiur_mover::cli`].
fn server_spec_path(arg: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(arg) = arg {
        return Ok(arg);
    }
    if let Ok(env) = std::env::var(kopiur_mover::env::SERVER_SPEC_PATH) {
        return Ok(PathBuf::from(env));
    }
    Err(SpecError::ServerSpecPathMissing.into())
}

fn load_server_spec(path: &PathBuf) -> Result<ServerWorkSpec> {
    let raw = std::fs::read_to_string(path).map_err(|source| SpecError::ServerSpecRead {
        path: path.clone(),
        source,
    })?;
    let spec: ServerWorkSpec =
        serde_json::from_str(&raw).map_err(|source| SpecError::ServerSpecParse {
            path: path.clone(),
            source,
        })?;
    Ok(spec)
}
