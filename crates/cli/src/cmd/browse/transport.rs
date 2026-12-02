//! The two transports a CLI read can go through — the warm in-cluster session
//! pod or a local kopia binary (`--local`) — behind one [`SnapshotAccess`].

use tokio::io::AsyncWrite;

use kopiur_kopia::{DirManifest, ObjectId, SessionCmd};
use kopiur_ops::browse::{SnapshotAccess, parse_dir_manifest, root_oid_from_list};

use crate::cli::BrowseCommonArgs;
use crate::context::KubeCtx;
use crate::error::CliError;

impl SnapshotAccess for super::local::LocalSession {
    type Error = CliError;

    async fn snapshot_root(&mut self, kopia_snapshot_id: &str) -> Result<ObjectId, CliError> {
        let out = self.run_capture(SessionCmd::SnapshotListJson).await?;
        Ok(root_oid_from_list(&out, kopia_snapshot_id)?)
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<DirManifest, CliError> {
        let out = self
            .run_capture(SessionCmd::ShowObject { oid: oid.clone() })
            .await?;
        Ok(parse_dir_manifest(&out, oid)?)
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<u64, CliError> {
        self.run_stream(SessionCmd::ShowObject { oid: oid.clone() }, sink)
            .await
    }
}

/// The selected transport. Exhaustive: a new transport must implement every
/// read before it compiles.
pub enum Transport {
    /// The in-cluster warm session pod (the default).
    Session(super::session::ExecSession),
    /// A local kopia binary (`--local`).
    Local(super::local::LocalSession),
}

impl SnapshotAccess for Transport {
    type Error = CliError;

    async fn snapshot_root(&mut self, id: &str) -> Result<ObjectId, CliError> {
        match self {
            Transport::Session(s) => Ok(s.snapshot_root(id).await?),
            Transport::Local(l) => l.snapshot_root(id).await,
        }
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<DirManifest, CliError> {
        match self {
            Transport::Session(s) => Ok(s.list_dir(oid).await?),
            Transport::Local(l) => l.list_dir(oid).await,
        }
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<u64, CliError> {
        match self {
            Transport::Session(s) => Ok(s.read_file(oid, sink).await?),
            Transport::Local(l) => l.read_file(oid, sink).await,
        }
    }
}

/// Open the transport the flags select.
/// Which transport the flags select, for target resolution.
pub(super) fn transport_of(common: &BrowseCommonArgs) -> super::resolve::SessionTransport {
    if common.local {
        super::resolve::SessionTransport::Local
    } else {
        super::resolve::SessionTransport::Pod
    }
}

pub(super) async fn open_transport(
    ctx: &KubeCtx,
    common: &BrowseCommonArgs,
    target: &super::resolve::BrowseTarget,
) -> Result<Transport, CliError> {
    if common.local {
        Ok(Transport::Local(
            super::local::LocalSession::connect(ctx, target, common.kopia_bin.as_deref()).await?,
        ))
    } else {
        Ok(Transport::Session(
            super::session::ExecSession::ensure(
                ctx,
                target,
                common.ttl(),
                // Resolve-only: there is no `--image` flag, so a session always
                // runs the mover image the operator runs.
                &super::session::MoverImageSource::DiscoverFromControllerDeployment,
                &super::session::StderrProgress::for_repository(&target.repo.name),
            )
            .await?,
        ))
    }
}
