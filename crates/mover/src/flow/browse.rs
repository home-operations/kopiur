//! The `BrowseSession` flow (M7a): a read-only connect held open until its TTL.

use std::time::Duration;

use kopiur_kopia::KopiaClient;
use tracing::{error, info};

use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::workspec::{BrowseSessionOp, MoverWorkSpec, RepositoryAccess};

use crate::flow::connect::PreparedConnect;

// The volume is mounted by this constant; the connect below has to match it.
const _: () = assert!(matches!(
    BrowseSessionOp::REPOSITORY_ACCESS,
    RepositoryAccess::ReadOnly
));

/// Drive a `BrowseSession` run (M7a): connect to the repository **read-only**
/// (`repository connect --readonly` — the read-only bit persists in the client
/// config, so on direct storage nothing this pod later execs can mutate the repo;
/// a kopia server ignores the bit, and there only the commands
/// ([`kopiur_kopia::SessionCmd`]) are what keeps a session from writing), write the
/// readiness marker so the pod's `kopiur-mover ready` probe starts passing,
/// then idle until the TTL elapses and exit cleanly. The CLI drives the actual
/// reads ([`kopiur_kopia::SessionCmd`]) via pod exec while the pod is Ready.
///
/// Unlike maintenance/verify/replicate there is NO status to PATCH: the
/// session's `targetRef` names nothing the controller owns. A failure here
/// logs the actionable error (class + message) and exits non-zero so the Job
/// goes `Failed` and the CLI surfaces the pod logs.
pub(crate) async fn run_browse_session_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BrowseSessionOp,
    connect: &PreparedConnect,
) -> Result<()> {
    info!(
        backend = spec.repository.kind_str(),
        ttl_seconds = op.ttl_seconds,
        session = %spec.target_ref.name,
        "starting browse session (read-only connect)"
    );
    browse_connect_read_only(client, spec, connect).await?;
    // NO throttle here, and not by oversight: a browse session's work spec is
    // built by the CLI (`crates/cli/src/cmd/browse/session.rs`) with
    // `throttle: Default::default()`, so `spec.throttle` is structurally always
    // empty and the call would be a guaranteed no-op. The session's reads run
    // through `kopia` invocations the CLI execs into this pod; giving them a cap
    // means teaching the CLI to resolve the repository's `moverDefaults` first.

    signal_session_ready(op)?;

    tokio::time::sleep(Duration::from_secs(op.ttl_seconds)).await;
    info!(
        ttl_seconds = op.ttl_seconds,
        "browse session TTL elapsed; exiting"
    );
    Ok(())
}

/// The browse session's read-only connect (`repository connect --readonly`),
/// logged with its class on failure.
async fn browse_connect_read_only(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    connect: &PreparedConnect,
) -> Result<()> {
    // The session is dropped: the reads are exec'd into this pod by the CLI, which
    // finds the connection in the kopia config file.
    let connected = match connect {
        PreparedConnect::Direct(connect) => client
            .repository_connect_readonly(connect, spec.cache)
            .await
            .map(drop),
        PreparedConnect::Server(server) => client
            .repository_connect_server_readonly(&server.to_kopia(), spec.cache)
            .await
            .map(drop),
    };
    if let Err(e) = connected {
        // Mirrors the maintenance connect-failure logging (class + message) so
        // `kubectl logs` on the session pod tells the whole story — minus the
        // status PATCH, which has no target for a browse session.
        error!(class = %e.class(), "browse session read-only connect failed");
        return Err(MoverError::Kopia {
            op: KopiaOp::BrowseConnect,
            source: e,
        });
    }
    Ok(())
}

/// Write the readiness marker the pod's `kopiur-mover ready` probe checks.
fn signal_session_ready(op: &BrowseSessionOp) -> Result<()> {
    // Signal readiness: the marker flips the pod Ready so the CLI knows the
    // session is exec-able. A marker that cannot be written would leave the
    // pod NotReady forever, so it is terminal (non-zero exit), not best-effort.
    let marker = std::path::Path::new(kopiur_mover::env::READY_MARKER);
    std::fs::write(marker, b"ready").map_err(|source| MoverError::ReadyMarkerWrite {
        path: marker.to_path_buf(),
        source,
    })?;
    info!(
        marker = %marker.display(),
        ttl_seconds = op.ttl_seconds,
        "browse session ready; holding the read-only connection until the TTL elapses"
    );
    Ok(())
}
