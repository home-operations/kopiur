//! The browse data-plane: read-only access to a snapshot's files.
//!
//! Every reader — `kubectl kopiur ls|cat|download|browse` and the web UI —
//! goes through one [`SnapshotAccess`] trait, so the path walk, the manifest
//! parsing, and the "is this a file or a directory" decisions are written once
//! and unit-tested against a fake:
//! - [`session::ExecSession`] (the default): a warm in-cluster mover Job holds
//!   a **read-only** repository connection; reads are pod-exec'd through the
//!   closed [`SessionCmd`](kopiur_kopia::SessionCmd) surface. Credentials never
//!   leave the cluster.
//! - the CLI's `--local` transport: a local kopia binary connects read-only
//!   from the user's machine. It lives in `kubectl kopiur` (it needs `get
//!   secrets` on the caller's own RBAC), and implements the same trait.

pub mod resolve;
pub mod session;

use std::future::Future;

use tokio::io::AsyncWrite;

use kopiur_kopia::model::EntryKind;
use kopiur_kopia::{DirEntry, DirManifest, ObjectId, SessionCmd, SnapshotListEntry};

use crate::error::OpsError;

/// kopia's directory-manifest stream marker.
const DIR_STREAM: &str = "kopia:directory";

/// Transport-agnostic snapshot reads. Every transport implements this, so
/// `ls`/`cat`/`download`/`browse` (CLI or web UI) share one core, tested
/// against a fake.
///
/// The associated [`SnapshotAccess::Error`] lets a transport carry its own
/// error type (the CLI's `--local` path fails in ways an in-cluster session
/// cannot), while `From<OpsError>` guarantees the shared walk below can always
/// raise the shared, actionable failures. Futures are `Send` so a server can
/// drive a read from a multi-threaded runtime.
pub trait SnapshotAccess {
    /// How this transport fails. Must absorb [`OpsError`], which the shared
    /// walk raises.
    type Error: std::error::Error + Send + Sync + 'static + From<OpsError>;

    /// The root directory object id of `kopia_snapshot_id`, from the
    /// repository's own catalog. Already validated: an [`ObjectId`], not a
    /// string a caller has to re-parse (and could forget to).
    fn snapshot_root(
        &mut self,
        kopia_snapshot_id: &str,
    ) -> impl Future<Output = Result<ObjectId, Self::Error>> + Send;

    /// A directory object's manifest.
    fn list_dir(
        &mut self,
        oid: &ObjectId,
    ) -> impl Future<Output = Result<DirManifest, Self::Error>> + Send;

    /// Stream a file object's raw bytes into `sink`, returning the byte count.
    fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
}

/// Parse `kopia snapshot list --json --all` output and find the root oid of
/// `id`. Pure.
pub fn root_oid_from_list(bytes: &[u8], id: &str) -> Result<ObjectId, OpsError> {
    let entries: Vec<SnapshotListEntry> =
        serde_json::from_slice(bytes).map_err(|e| OpsError::UnexpectedKopiaOutput {
            what: "the repository snapshot list".to_string(),
            detail: format!("not valid snapshot-list JSON: {e}"),
        })?;
    let entry = entries
        .into_iter()
        .find(|e| e.id == id)
        .ok_or_else(|| OpsError::SnapshotMissingInRepo { id: id.to_string() })?;
    match entry.root_entry {
        Some(root) if !root.obj.is_empty() => parse_oid(&root.obj),
        _ => Err(OpsError::UnexpectedKopiaOutput {
            what: format!("snapshot {id}"),
            detail: "the catalog entry carries no root object id".to_string(),
        }),
    }
}

/// Parse a `kopia show <dir-oid>` payload into a [`DirManifest`], verifying
/// the directory stream marker. Pure.
pub fn parse_dir_manifest(bytes: &[u8], oid: &ObjectId) -> Result<DirManifest, OpsError> {
    let manifest: DirManifest =
        serde_json::from_slice(bytes).map_err(|e| OpsError::UnexpectedKopiaOutput {
            what: format!("directory manifest {}", oid.as_str()),
            detail: format!("not a directory manifest: {e}"),
        })?;
    if manifest.stream != DIR_STREAM {
        return Err(OpsError::UnexpectedKopiaOutput {
            what: format!("directory manifest {}", oid.as_str()),
            detail: format!(
                "stream marker was {:?}, expected {DIR_STREAM:?}",
                manifest.stream
            ),
        });
    }
    Ok(manifest)
}

/// Validate an object id read out of a repository manifest before it reaches
/// the session argv. A manifest entry is untrusted input: a value starting with
/// `-` would otherwise be parsed by kopia as a flag.
pub fn parse_oid(oid: &str) -> Result<ObjectId, OpsError> {
    ObjectId::parse(oid).map_err(|e| OpsError::UnexpectedKopiaOutput {
        what: "a directory manifest entry".into(),
        detail: e.to_string(),
    })
}

impl SnapshotAccess for session::ExecSession {
    type Error = OpsError;

    async fn snapshot_root(&mut self, kopia_snapshot_id: &str) -> Result<ObjectId, OpsError> {
        let out = self.exec_capture(SessionCmd::SnapshotListJson).await?;
        root_oid_from_list(&out, kopia_snapshot_id)
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<DirManifest, OpsError> {
        let out = self
            .exec_capture(SessionCmd::ShowObject { oid: oid.clone() })
            .await?;
        parse_dir_manifest(&out, oid)
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<u64, OpsError> {
        self.exec_stream(SessionCmd::ShowObject { oid: oid.clone() }, sink)
            .await
    }
}

/// Split a user path into components, rejecting absolute paths and `..`
/// (paths are always relative to the snapshot root; there is nothing above
/// it). `.` and empty components (`a//b`) are skipped. Pure.
pub fn validate_rel_path(path: &str) -> Result<Vec<String>, OpsError> {
    if path.starts_with('/') {
        return Err(OpsError::InvalidPath {
            path: path.to_string(),
            reason: "absolute paths are not allowed".to_string(),
        });
    }
    let mut components = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(OpsError::InvalidPath {
                    path: path.to_string(),
                    reason: "`..` components are not allowed".to_string(),
                });
            }
            other => components.push(other.to_string()),
        }
    }
    Ok(components)
}

/// Where a walk landed: the snapshot root itself, or a named entry.
#[derive(Debug)]
pub enum Walked {
    /// The snapshot root directory (an empty path).
    Root {
        /// The root directory object id.
        oid: ObjectId,
    },
    /// A directory/file entry below the root.
    Entry {
        /// The full path walked, for messages.
        path: String,
        /// The manifest entry.
        entry: DirEntry,
    },
}

/// Walk `components` down from `root_oid`, one manifest level at a time.
/// Transport-agnostic and tested against a fake [`SnapshotAccess`].
pub async fn walk<A: SnapshotAccess + ?Sized>(
    access: &mut A,
    root_oid: &ObjectId,
    components: &[String],
) -> Result<Walked, A::Error> {
    let Some((last, parents)) = components.split_last() else {
        return Ok(Walked::Root {
            oid: root_oid.clone(),
        });
    };
    let mut dir_oid = root_oid.clone();
    let mut walked: Vec<&str> = Vec::new();
    for parent in parents {
        let manifest = access.list_dir(&dir_oid).await?;
        walked.push(parent);
        let entry = manifest
            .entries
            .into_iter()
            .find(|e| &e.name == parent)
            .ok_or_else(|| OpsError::PathNotFound {
                path: walked.join("/"),
            })?;
        dir_oid = match entry.kind() {
            EntryKind::Dir => parse_oid(&entry.obj)?,
            EntryKind::File | EntryKind::Symlink | EntryKind::Other(_) => {
                return Err(OpsError::NotADirectory {
                    path: walked.join("/"),
                    entry_type: entry.entry_type,
                }
                .into());
            }
        };
    }
    let manifest = access.list_dir(&dir_oid).await?;
    walked.push(last);
    let entry = manifest
        .entries
        .into_iter()
        .find(|e| &e.name == last)
        .ok_or_else(|| OpsError::PathNotFound {
            path: walked.join("/"),
        })?;
    Ok(Walked::Entry {
        path: walked.join("/"),
        entry,
    })
}

/// Walk to a path and list it: the root for an empty path, or a `d` entry's
/// object (a file is refused with the ls hint). Returns the directory's object
/// id alongside its manifest, so a caller that navigates (the REPL) can keep
/// the id without re-walking.
pub async fn walk_to_dir<A: SnapshotAccess + ?Sized>(
    access: &mut A,
    root_oid: &ObjectId,
    components: &[String],
) -> Result<(ObjectId, DirManifest), A::Error> {
    let oid = match walk(access, root_oid, components).await? {
        Walked::Root { oid } => oid,
        Walked::Entry { path, entry } => match entry.kind() {
            EntryKind::Dir => parse_oid(&entry.obj)?,
            EntryKind::File | EntryKind::Symlink | EntryKind::Other(_) => {
                return Err(OpsError::NotADirectory {
                    path,
                    entry_type: entry.entry_type,
                }
                .into());
            }
        },
    };
    let manifest = access.list_dir(&oid).await?;
    Ok((oid, manifest))
}

/// Walk to a path that must be a regular file, returning its validated object
/// id and manifest entry.
pub async fn walk_to_file<A: SnapshotAccess + ?Sized>(
    access: &mut A,
    root_oid: &ObjectId,
    components: &[String],
    original: &str,
) -> Result<(ObjectId, DirEntry), A::Error> {
    if components.is_empty() {
        return Err(OpsError::IsADirectory {
            path: original.to_string(),
        }
        .into());
    }
    match walk(access, root_oid, components).await? {
        Walked::Root { .. } => Err(OpsError::IsADirectory {
            path: original.to_string(),
        }
        .into()),
        Walked::Entry { path, entry } => match entry.kind() {
            EntryKind::File => {
                let oid = parse_oid(&entry.obj)?;
                Ok((oid, entry))
            }
            EntryKind::Dir => Err(OpsError::IsADirectory { path }.into()),
            EntryKind::Symlink | EntryKind::Other(_) => Err(OpsError::NotAFile {
                path,
                entry_type: entry.entry_type,
            }
            .into()),
        },
    }
}

#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "testutil"))]
pub mod testutil;
