//! Copy CRs whose kopia snapshot no longer exists in the destination (#935).
//!
//! When something other than Kopiur deletes a copied manifest, the next run
//! copies the snapshot again under a NEW manifest id and creates a new CR. The
//! old CR then claims a snapshot that is gone. Left in place it holds a slot in
//! the retention count that a real copy should have, and it is never pruned for
//! what it is.

use std::collections::BTreeSet;

use kopiur_kopia::SnapshotListEntry;

use super::CopyRow;

/// The manifest ids present in a destination listing.
pub fn manifest_ids(listing: &[SnapshotListEntry]) -> BTreeSet<String> {
    listing.iter().map(|e| e.id.clone()).collect()
}

/// A replication's copy rows, split by whether their snapshot still exists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyRows {
    /// Rows backed by a manifest. The only rows a pruning mode may count.
    pub live: Vec<CopyRow>,
    /// Rows whose manifest is gone, to be removed without touching the
    /// repository.
    pub stale: Vec<CopyRow>,
    /// Gone too, but pinned: Kopiur never removes a pinned row by itself.
    pub stale_pinned: Vec<CopyRow>,
}

/// Split `rows` against the manifest ids `present` in the destination. **Pure.**
pub fn split_stale(rows: Vec<CopyRow>, present: &BTreeSet<String>) -> CopyRows {
    let mut out = CopyRows::default();
    for row in rows {
        if present.contains(&row.snapshot_id) {
            out.live.push(row);
        } else if row.pinned {
            out.stale_pinned.push(row);
        } else {
            out.stale.push(row);
        }
    }
    out
}
