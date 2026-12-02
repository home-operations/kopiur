//! The typed reading of a [`DirEntry`]'s kind and display size.
//!
//! `DirEntry.entry_type` stays the raw `String` kopia emitted (so the manifest
//! round-trips byte-for-byte and errors can quote it), and every consumer that
//! *decides* on it goes through [`DirEntry::kind`] and matches exhaustively —
//! a string comparison against `"d"` cannot notice a fourth kind.

use super::DirEntry;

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
