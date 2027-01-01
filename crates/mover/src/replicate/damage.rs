//! Copies that lack files the source snapshot has.
//!
//! When kopia cannot read some of a source's files, `snapshot migrate` still saves the
//! copy without them, exits 0, and calls it "already migrated" from then on, so neither
//! the post-verify nor a later run notices.
//!
//! Only a comparison with the original tells such a copy from a complete one
//! ([`unreadable_in_copy`]), and the source's retention removes the original sooner or
//! later. So the run that can compare records the result on the copy's `Snapshot`
//! (`status.copiedFrom.unreadableEntries`), and later runs count from there.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kopiur_api::consts::{ORIGIN_LABEL, SNAPSHOT_REPLICATION_LABEL};
use kopiur_api::snapshot::{Origin, Snapshot};
use kopiur_kopia::SnapshotListEntry;
use kube::ResourceExt;

use super::prune_run::list_copy_rows;
use super::select::complete;
use super::{
    CopyCorrespondence, CopyRow, IdentityTriple, PruneOutcome, SnapKey, copy_owned_by,
    entry_triple, split_stale, triple_spec,
};

/// A copy in the destination that lacks files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamagedCopy {
    /// The copy's identity.
    pub identity: IdentityTriple,
    /// When the snapshot was taken, where known.
    pub start_time: Option<DateTime<Utc>>,
    /// Its manifest id in the destination.
    pub id: String,
    /// How many files and directories it lacks.
    pub unreadable: u32,
}

impl From<&CopyRow> for DamagedCopy {
    fn from(row: &CopyRow) -> Self {
        Self {
            identity: row.identity.clone(),
            start_time: row.start_time,
            id: row.snapshot_id.clone(),
            unreadable: row.unreadable,
        }
    }
}

/// How many entries `copy` lacks because kopia could not read them from `original`.
/// **Pure.**
///
/// A healthy copy reports no unreadable entry, even one of a backup that skipped files
/// itself: it reads the source snapshot, where those are simply absent. The exception is
/// a destination seeded blob by blob. It holds the source's own manifests, counts
/// included, which the identical root object gives away.
pub(super) fn unreadable_in_copy(original: &SnapshotListEntry, copy: &SnapshotListEntry) -> u32 {
    fn root(e: &SnapshotListEntry) -> Option<&str> {
        e.root_entry.as_ref().map(|r| r.obj.as_str())
    }
    let same_manifest = root(copy).is_some() && root(copy) == root(original);
    if same_manifest {
        0
    } else {
        u32::try_from(copy.unreadable_entries()).unwrap_or(u32::MAX)
    }
}

/// The damaged copies among those whose original the source still has. **Pure.**
pub fn damaged_copies(
    source: &[SnapshotListEntry],
    selected: &BTreeSet<IdentityTriple>,
    dest: &[SnapshotListEntry],
) -> Vec<DamagedCopy> {
    let on_source: BTreeMap<SnapKey, &SnapshotListEntry> = complete(source)
        .map(|e| ((entry_triple(e), e.start_time), e))
        .collect();
    complete(dest)
        .filter(|e| selected.contains(&entry_triple(e)))
        .filter_map(|e| {
            let original = on_source.get(&(entry_triple(e), e.start_time))?;
            let unreadable = unreadable_in_copy(original, e);
            (unreadable > 0).then(|| DamagedCopy {
                identity: entry_triple(e),
                start_time: Some(e.start_time),
                id: e.id.clone(),
                unreadable,
            })
        })
        .collect()
}

/// What makes two findings the same copy: identity and start time. Not the id, which a pin
/// or unpin changes, also during a run. Only a CR without a start time has just its id.
type CopyKey<'a> = (&'a IdentityTriple, Result<DateTime<Utc>, &'a str>);

fn copy_key<'a>(
    identity: &'a IdentityTriple,
    start_time: Option<DateTime<Utc>>,
    id: &'a str,
) -> CopyKey<'a> {
    (identity, start_time.ok_or(id))
}

fn row_key(row: &CopyRow) -> CopyKey<'_> {
    copy_key(&row.identity, row.start_time, &row.snapshot_id)
}

/// The damaged copies there are after pruning: the ones this run `found` by comparing and
/// has not pruned, then the ones remembered on their CR. **Pure.**
pub fn damage_left(found: &[DamagedCopy], pruned: &PruneOutcome) -> Vec<DamagedCopy> {
    let kept: BTreeSet<CopyKey> = pruned.kept_rows.iter().map(row_key).collect();
    let gone: BTreeSet<CopyKey> = pruned
        .deleted_rows
        .iter()
        .map(row_key)
        .filter(|key| !kept.contains(key))
        .collect();
    let mut left: Vec<DamagedCopy> = found
        .iter()
        .filter(|d| !gone.contains(&copy_key(&d.identity, d.start_time, &d.id)))
        .cloned()
        .collect();
    let counted: BTreeSet<CopyKey> = found
        .iter()
        .map(|d| copy_key(&d.identity, d.start_time, &d.id))
        .collect();
    left.extend(
        pruned
            .kept_rows
            .iter()
            .filter(|r| r.unreadable > 0 && !counted.contains(&row_key(r)))
            .map(DamagedCopy::from),
    );
    left
}

/// What has to be written to this replication's existing copy CRs, by manifest id: the
/// CR's name and the count, where it records another one. **Pure.**
pub(super) fn damage_to_record(
    existing: &[Snapshot],
    repl_name: &str,
    correspondence: &[CopyCorrespondence],
) -> BTreeMap<String, (String, u32)> {
    let found: BTreeMap<&str, u32> = correspondence
        .iter()
        .map(|c| (c.dest_entry.id.as_str(), c.unreadable))
        .collect();
    let label = kopiur_api::naming::label_value(repl_name);
    existing
        .iter()
        .filter(|s| {
            let origin = s.labels().get(ORIGIN_LABEL).and_then(|v| Origin::parse(v));
            // `copy_owned_by` expects rows selected by this label, and `existing` is not.
            origin == Some(Origin::Replicated)
                && s.labels().get(SNAPSHOT_REPLICATION_LABEL) == Some(&label)
                && copy_owned_by(s, repl_name)
        })
        .filter_map(|s| {
            let status = s.status.as_ref()?;
            let id = &status.snapshot.as_ref()?.kopia_snapshot_id;
            let recorded = status.copied_from.as_ref()?.unreadable_entries;
            let unreadable = *found.get(id.as_str())?;
            (unreadable != recorded.unwrap_or(0)).then(|| (id.clone(), (s.name_any(), unreadable)))
        })
        .collect()
}

/// The damaged copies this replication's CRs remember, for a run that has no source
/// snapshot to compare with and prunes nothing. Copies missing from `dest_listing` are
/// left out.
pub async fn remembered_damage(
    api: &kube::Api<Snapshot>,
    repl_name: &str,
    dest_repo_uid: &str,
    dest_listing: &[SnapshotListEntry],
) -> Result<Vec<DamagedCopy>, kube::Error> {
    let rows = list_copy_rows(api, repl_name, dest_repo_uid).await?;
    Ok(split_stale(rows, dest_listing, &BTreeSet::new())
        .live
        .iter()
        .filter(|r| r.unreadable > 0)
        .map(DamagedCopy::from)
        .collect())
}

/// Name (up to 10) damaged copies in the log. Every run repeats this: the damage
/// does not go away by itself. It does not suggest deleting them: a seed never
/// runs again, `latestOnly` only copies the newest snapshot, and the source may no
/// longer have the original, so the partial copy may be all there will ever be.
pub fn warn_damaged(damaged: &[DamagedCopy]) {
    if damaged.is_empty() {
        return;
    }
    let sample = damaged
        .iter()
        .take(10)
        .map(|d| {
            let at = d.start_time.map_or("?".to_string(), |t| t.to_rfc3339());
            format!(
                "{}@{at} (id {}, {} unreadable)",
                triple_spec(&d.identity),
                d.id,
                d.unreadable
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    tracing::warn!(
        count = damaged.len(),
        %sample,
        "copies are missing files that kopia could not read from the source; the partial copies \
         are kept. Fix: check the source with `kopia snapshot verify`"
    );
}
