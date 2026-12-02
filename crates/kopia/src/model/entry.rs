//! A kopia directory manifest (`kopia show <dir-object-id>`): its entries, and
//! the typed reading of an entry's kind and display size.
//!
//! `DirEntry.entry_type` stays the raw `String` kopia emitted (so the manifest
//! round-trips byte-for-byte and errors can quote it), and every consumer that
//! *decides* on it goes through [`DirEntry::kind`] and matches exhaustively —
//! a string comparison against `"d"` cannot notice a fourth kind.

use serde::{Deserialize, Serialize};

/// One entry of a kopia directory manifest (`kopia show <dir-object-id>`).
///
/// Files carry a top-level `size`; directories instead embed an aggregate
/// [`DirSummaryLite`] under `summ`. All fields beyond name/type/obj are
/// optional because kopia omits what doesn't apply to the entry type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    /// Entry name (a single path component, never a path).
    pub name: String,
    /// Entry type: `"d"` (directory), `"f"` (file), `"s"` (symlink).
    #[serde(rename = "type")]
    pub entry_type: String,
    /// The kopia object id backing the entry — a directory's `obj` can be
    /// `kopia show`n for the next manifest level; a file's streams its bytes.
    pub obj: String,
    /// File size in bytes (files only; directories report sizes via `summ`).
    #[serde(default)]
    pub size: Option<i64>,
    /// Modification time as kopia rendered it (RFC3339; kept as a string so an
    /// unusual kopia rendering can never fail the whole manifest parse).
    #[serde(default)]
    pub mtime: Option<String>,
    /// Unix permission bits as an octal string (e.g. `"0755"`).
    #[serde(default)]
    pub mode: Option<String>,
    /// Aggregate subtree summary (directories only).
    #[serde(default)]
    pub summ: Option<DirSummaryLite>,
}

/// The aggregate subtree counters under a directory entry's `summ` block —
/// the subset of [`DirSummary`](super::DirSummary) a directory listing renders. All optional:
/// kopia may extend or omit counters across releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirSummaryLite {
    /// Total logical size of the subtree in bytes.
    #[serde(default)]
    pub size: Option<i64>,
    /// Number of files in the subtree.
    #[serde(default)]
    pub files: Option<i64>,
    /// Number of directories in the subtree.
    #[serde(default)]
    pub dirs: Option<i64>,
}

/// A kopia directory manifest: what `kopia show <dir-object-id>` emits —
/// `{"stream":"kopia:directory","entries":[…]}`. (`kopia show` on a *file*
/// object streams the file's raw bytes instead, so callers must check
/// [`DirEntry::kind`] before showing an object as a directory.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirManifest {
    /// The manifest stream marker; `"kopia:directory"` for directory objects.
    pub stream: String,
    /// The directory's entries, in kopia's on-manifest order.
    #[serde(default)]
    pub entries: Vec<DirEntry>,
}

/// What a directory-manifest entry is. Exhaustive over the types kopia
/// documents, plus [`EntryKind::Other`] carrying anything else verbatim (a
/// socket, a device node, a type a future kopia introduces).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// `"f"`: a regular file.
    File,
    /// `"d"`: a directory.
    Dir,
    /// `"s"`: a symbolic link.
    Symlink,
    /// Any other type string, exactly as kopia reported it.
    Other(String),
}

impl DirEntry {
    /// The entry's kind, parsed from `entry_type`.
    pub fn kind(&self) -> EntryKind {
        match self.entry_type.as_str() {
            "f" => EntryKind::File,
            "d" => EntryKind::Dir,
            "s" => EntryKind::Symlink,
            other => EntryKind::Other(other.to_string()),
        }
    }

    /// The size to display: a file's own `size`, else a directory's subtree
    /// total from `summ` (a directory's own `size` is absent).
    pub fn display_size(&self) -> Option<i64> {
        self.size
            .or_else(|| self.summ.as_ref().and_then(|s| s.size))
    }
}
