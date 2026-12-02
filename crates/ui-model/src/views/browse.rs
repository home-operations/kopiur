//! Browse-session read models: directory listings inside a snapshot and the
//! session that serves them.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// What a directory entry is, inside a browse session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link.
    Symlink,
    /// Anything else kopia reported — a socket, a device node, or a type this
    /// build does not recognize.
    Other {
        /// The entry type exactly as kopia reported it.
        raw: String,
    },
}

/// One entry in a browsed snapshot directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DirEntryView {
    /// The entry's basename.
    pub name: String,
    /// What the entry is.
    pub kind: EntryKind,
    /// Size in bytes, for files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    /// RFC3339 modification time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
    /// Unix mode as kopia rendered it, e.g. `drwxr-xr-x`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// One page of a browsed directory, plus the session that served it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DirListing {
    /// The directory path inside the snapshot.
    pub path: String,
    /// The entries in this page.
    pub entries: Vec<DirEntryView>,
    /// How many entries the directory holds in total.
    pub total: usize,
    /// Index of the first entry in `entries` within the directory.
    pub offset: usize,
    /// Maximum entries the server was asked to return.
    pub limit: usize,
    /// The browse session this listing came from — the SPA reuses it for the
    /// next navigation instead of paying for a new mover pod.
    pub session: SessionInfo,
}

/// A browse session: a long-lived mover Job the UI execs into to read a
/// snapshot's contents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionInfo {
    /// Namespace the session's Job runs in.
    pub namespace: String,
    /// Name of the session's Job.
    pub job: String,
    /// Name of the Job's pod, once scheduled.
    ///
    /// Populated by the browse endpoints, which have to resolve the pod anyway
    /// to exec into it. Always **absent** on the sessions listed by
    /// `RepositoryDetail.sessions`: naming the pod there would cost a `pods`
    /// LIST per repository detail view to show a string nothing navigates by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
    /// True when an existing session was reused rather than a new one started.
    pub reused: bool,
    /// RFC3339 timestamp of when the session will be reaped if left idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The largest single file `GET …/file` will stream, in bytes, as this
    /// deployment is configured (`KOPIUR_UI_MAX_DOWNLOAD_BYTES`).
    ///
    /// Published so the file table can disable an oversized entry *with the
    /// reason* before the user clicks. This is a second gate, not the gate: the
    /// server still refuses an oversized download with a `413`
    /// `download-too-large`. But a download is a top-level navigation, so that
    /// refusal is rendered by the browser as a tab full of JSON — the SPA never
    /// sees it and cannot turn it into a message.
    ///
    /// A `DirEntryView.size` of `null` means kopia reported no size, which is
    /// the `422` `download-size-unknown` case: not comparable against this, and
    /// not the same as zero.
    pub download_max_bytes: i64,
    /// The largest kopia JSON manifest the server will buffer while walking the
    /// snapshot, in bytes (`KOPIUR_UI_MAX_MANIFEST_BYTES`).
    ///
    /// This is what a `422` `directory-too-large` / `catalog-too-large` is
    /// measured against — a *listing* bound, not a download bound — so the SPA
    /// can explain a refused directory rather than reporting it as empty.
    pub manifest_max_bytes: i64,
}
