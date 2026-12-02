//! [`CappedAccess`]: the [`SnapshotAccess`] that bounds how much kopia output
//! the server will buffer.

use kopiur_kopia::{ObjectId, SessionCmd};
use kopiur_ops::browse::SnapshotAccess;
use kopiur_ops::browse::session::ExecSession;
use kopiur_ops::error::OpsError;

use super::limited;

/// A [`SnapshotAccess`] over a session pod whose JSON captures are capped.
///
/// The cap is the whole reason this exists rather than using `ExecSession`'s own
/// `SnapshotAccess` impl: `exec_capture` buffers a manifest with no bound, and a
/// directory with a few million entries would be answered by the UI pod being
/// OOM-killed. Here it is a 422 that names the limit.
///
/// File *content* deliberately does not go through here — it streams
/// ([`download::stream_file`]) — so the cap applies to manifests only.
///
/// [`download::stream_file`]: super::download::stream_file
pub struct CappedAccess {
    session: ExecSession,
    manifest_cap: u64,
    /// Set when a capture was cut off, so the handler can tell "this directory
    /// is too big" from "the exec failed".
    exceeded: bool,
}

impl CappedAccess {
    /// Wrap a session, capping every JSON capture at `manifest_cap` bytes.
    pub fn new(session: ExecSession, manifest_cap: u64) -> Self {
        Self {
            session,
            manifest_cap,
            exceeded: false,
        }
    }

    /// Whether a capture hit the cap.
    pub fn exceeded(&self) -> bool {
        self.exceeded
    }

    /// Give the session back, for the streaming download that follows a walk.
    pub fn into_session(self) -> ExecSession {
        self.session
    }

    /// Run one session command and buffer its stdout, refusing to grow past the
    /// cap.
    async fn capture_capped(&mut self, cmd: SessionCmd) -> Result<Vec<u8>, OpsError> {
        let mut sink = CappedSink::new(Vec::new(), self.manifest_cap);
        let result = self.session.exec_stream(cmd, &mut sink).await;
        if sink.exceeded() {
            self.exceeded = true;
        }
        result?;
        Ok(sink.into_inner())
    }
}

impl SnapshotAccess for CappedAccess {
    type Error = OpsError;

    async fn snapshot_root(&mut self, kopia_snapshot_id: &str) -> Result<ObjectId, OpsError> {
        let out = self.capture_capped(SessionCmd::SnapshotListJson).await?;
        kopiur_ops::browse::root_oid_from_list(&out, kopia_snapshot_id)
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<kopiur_kopia::DirManifest, OpsError> {
        let out = self
            .capture_capped(SessionCmd::ShowObject { oid: oid.clone() })
            .await?;
        kopiur_ops::browse::parse_dir_manifest(&out, oid)
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<u64, OpsError> {
        self.session
            .exec_stream(SessionCmd::ShowObject { oid: oid.clone() }, sink)
            .await
    }
}

/// An [`AsyncWrite`](tokio::io::AsyncWrite) that refuses to accept more than
/// `cap` bytes.
///
/// Unlike [`download::ExactSink`], which enforces a size the snapshot promised,
/// this enforces a size the *operator* chose: it is a memory bound on buffering
/// untrusted kopia output, not a correctness check on a transfer.
///
/// [`download::ExactSink`]: super::download::ExactSink
pub type CappedSink<W> = limited::LimitedSink<W, Capped>;

/// The [`limited::Overrun`] policy of [`CappedSink`]: name the knob.
pub struct Capped;

impl limited::Overrun for Capped {
    fn error(cap: u64) -> std::io::Error {
        std::io::Error::other(format!(
            "the kopia output exceeded KOPIUR_UI_MAX_MANIFEST_BYTES ({cap} bytes)"
        ))
    }
}

impl<W> CappedSink<W> {
    /// Wrap `inner`, accepting at most `cap` bytes.
    pub fn new(inner: W, cap: u64) -> Self {
        Self::limited(inner, cap)
    }

    /// Whether a write was refused for exceeding the cap.
    pub fn exceeded(&self) -> bool {
        self.refused()
    }
}

// --- shared plumbing --------------------------------------------------------
