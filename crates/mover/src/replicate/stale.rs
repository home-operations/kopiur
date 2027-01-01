//! Copy CRs whose kopia snapshot no longer exists in the destination (#935).
//!
//! When something other than Kopiur deletes a copied manifest, the next run
//! copies the snapshot again under a NEW manifest id and creates a new CR. The
//! old CR then claims a snapshot that is gone. Left in place it holds a slot in
//! the retention count that a real copy should have, and it is never pruned for
//! what it is.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_kopia::SnapshotListEntry;

use super::{CopyRow, SnapKey, entry_triple};

/// What a run does with a copy CR whose snapshot the destination does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostCopies {
    /// Remove it.
    Remove,
    /// Leave it, uncounted: the destination may not be the right repository.
    Keep,
}

/// A replication's copy rows, split by whether their snapshot still exists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyRows {
    /// Rows backed by a snapshot. The only rows a pruning mode may count.
    pub live: Vec<CopyRow>,
    /// Rows whose snapshot is gone, to be removed without touching the
    /// repository.
    pub stale: Vec<CopyRow>,
    /// Gone too, but pinned: Kopiur never removes a pinned row by itself.
    pub stale_pinned: Vec<CopyRow>,
}

/// Whether every row's recorded id is in the listing, i.e. there is nothing to
/// split. **Pure.**
pub fn all_present(rows: &[CopyRow], listing: &[SnapshotListEntry]) -> bool {
    let present: BTreeSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    rows.iter()
        .all(|r| present.contains(r.snapshot_id.as_str()))
}

/// Split `rows` against a listing of the destination. **Pure.** `owned` are the
/// ids any `Snapshot` CR of the repository records; `rows` need not be repeated
/// there.
///
/// A missing id alone does not make a row stale: kopia gives a snapshot a new id
/// on every pin and manifest edit, and the row may not have caught up. If the
/// listing has a snapshot with the row's identity and start time that no CR
/// records, it IS this row's snapshot. The row stays live, and pruning it
/// deletes the snapshot through the finalizer's own re-resolution of the id.
/// Calling it stale would leave a snapshot nobody owns.
pub fn split_stale(
    rows: Vec<CopyRow>,
    listing: &[SnapshotListEntry],
    owned: &BTreeSet<String>,
) -> CopyRows {
    let present: BTreeSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    let recorded: BTreeSet<String> = rows.iter().map(|r| r.snapshot_id.clone()).collect();
    let mut unrecorded: BTreeMap<SnapKey, usize> = BTreeMap::new();
    for e in listing
        .iter()
        .filter(|e| !recorded.contains(&e.id) && !owned.contains(&e.id))
    {
        *unrecorded
            .entry((entry_triple(e), e.start_time))
            .or_default() += 1;
    }
    // Each unrecorded snapshot can belong to one row only.
    let mut claim = |row: &CopyRow| {
        let Some(start) = row.start_time else {
            return false;
        };
        match unrecorded.get_mut(&(row.identity.clone(), start)) {
            Some(left) if *left > 0 => {
                *left -= 1;
                true
            }
            Some(_) | None => false,
        }
    };
    let mut out = CopyRows::default();
    for row in rows {
        if present.contains(row.snapshot_id.as_str()) || claim(&row) {
            out.live.push(row);
        } else if row.pinned {
            out.stale_pinned.push(row);
        } else {
            out.stale.push(row);
        }
    }
    out
}
