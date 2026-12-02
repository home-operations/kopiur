//! A fake [`SnapshotAccess`] for browse tests in this crate and its front ends.
//!
//! Compiled for this crate's own tests and, behind the `testutil` feature, for
//! the CLI's and the web console's (`kopiur-ops = { features = ["testutil"] }`
//! in their dev-dependencies). One fake rather than one per crate: the walk,
//! the REPL and the console's listing core are all driven by the same shape.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use kopiur_kopia::{DirManifest, ObjectId};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};

use super::{SnapshotAccess, parse_oid};
use crate::error::OpsError;

/// A fake transport: a map of dir-oid → manifest and, optionally, file-oid →
/// bytes. Generic over the transport's error type `E` (anything that absorbs
/// [`OpsError`]), so the CLI can drive its `CliError` paths through it.
pub struct FakeAccess<E> {
    /// The root directory's object id, returned by every `snapshot_root`.
    pub root: String,
    /// Directory manifests by object id.
    pub dirs: BTreeMap<String, DirManifest>,
    /// File contents by object id. `None` makes any `read_file` panic — for a
    /// test asserting the code under test never reads file content. An oid
    /// missing from `Some(map)` reads as empty.
    pub files: Option<BTreeMap<String, Vec<u8>>>,
    /// How many times `list_dir` was called.
    pub list_calls: usize,
    error: PhantomData<fn() -> E>,
}

impl<E> FakeAccess<E> {
    /// A fake rooted at `root` serving `dirs` and (when `Some`) `files`.
    pub fn new(
        root: &str,
        dirs: BTreeMap<String, DirManifest>,
        files: Option<BTreeMap<String, Vec<u8>>>,
    ) -> Self {
        Self {
            root: root.to_string(),
            dirs,
            files,
            list_calls: 0,
            error: PhantomData,
        }
    }
}

impl<E> SnapshotAccess for FakeAccess<E>
where
    E: std::error::Error + Send + Sync + 'static + From<OpsError>,
{
    type Error = E;

    async fn snapshot_root(&mut self, _id: &str) -> Result<ObjectId, E> {
        Ok(parse_oid(&self.root)?)
    }

    async fn list_dir(&mut self, oid: &ObjectId) -> Result<DirManifest, E> {
        self.list_calls += 1;
        self.dirs.get(oid.as_str()).cloned().ok_or_else(|| {
            OpsError::UnexpectedKopiaOutput {
                what: format!("dir {}", oid.as_str()),
                detail: "fake: unknown dir oid".into(),
            }
            .into()
        })
    }

    async fn read_file(
        &mut self,
        oid: &ObjectId,
        sink: &mut (dyn AsyncWrite + Unpin + Send),
    ) -> Result<u64, E> {
        let Some(files) = &self.files else {
            panic!(
                "this fake serves no file content, yet {} was read",
                oid.as_str()
            );
        };
        let bytes = files.get(oid.as_str()).cloned().unwrap_or_default();
        sink.write_all(&bytes).await.expect("fake sink write");
        Ok(bytes.len() as u64)
    }
}

/// A `kopia:directory` manifest with these `entries` (kopia's JSON shape).
pub fn manifest(entries: serde_json::Value) -> DirManifest {
    serde_json::from_value(serde_json::json!({
        "stream": "kopia:directory",
        "entries": entries
    }))
    .expect("manifest fixture")
}

/// ```text
/// root/          (oid kroot)
///   a.txt        (file, 16B, "hello kopiur e2e")
///   sub/         (dir, oid kdir-sub)
///     b.txt      (file, 11B, "nested data")
/// ```
pub fn two_level_tree<E>() -> FakeAccess<E> {
    let root = manifest(serde_json::json!([
        { "name": "a.txt", "type": "f", "obj": "kfile-a", "size": 16,
          "mtime": "2026-06-11T01:02:03.123456789Z" },
        { "name": "sub", "type": "d", "obj": "kdir-sub",
          "summ": { "size": 11, "files": 1, "dirs": 1 } }
    ]));
    let sub = manifest(serde_json::json!([
        { "name": "b.txt", "type": "f", "obj": "kfile-b", "size": 11 }
    ]));
    FakeAccess::new(
        "kroot",
        BTreeMap::from([("kroot".to_string(), root), ("kdir-sub".to_string(), sub)]),
        Some(BTreeMap::from([
            ("kfile-a".to_string(), b"hello kopiur e2e".to_vec()),
            ("kfile-b".to_string(), b"nested data".to_vec()),
        ])),
    )
}
