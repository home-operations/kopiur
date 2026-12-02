//! The pure pruning selections over copy CRs: `retention` (GFS per identity)
//! and `mirrorSource` (rows whose source snapshot is gone).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kopiur_api::common::Retention;
use kopiur_api::retention::{SnapshotLike, select_kept};
use kopiur_api::snapshot::Snapshot;

use super::{IdentityTriple, SnapKey};

/// The prune-relevant view of one copy CR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRow {
    /// The CR name (what a prune deletes).
    pub name: String,
    /// The identity triple from `status.snapshot.identity`.
    pub identity: IdentityTriple,
    /// Parsed `status.timing.startTime` — the mirror-source correlation key.
    pub start_time: Option<DateTime<Utc>>,
    /// Parsed `status.timing.endTime` — the GFS bucketing key.
    pub end_time: Option<DateTime<Utc>>,
    /// `spec.pin`: pinned rows are exempt from EVERY mover-initiated prune.
    pub pinned: bool,
}

/// Extract a [`CopyRow`] from a listed copy CR. `None` when the row carries no
/// usable identity — such a row is conservatively never pruned.
pub fn copy_row_from_snapshot(snap: &Snapshot) -> Option<CopyRow> {
    use kube::ResourceExt;
    let status = snap.status.as_ref()?;
    let info = status.snapshot.as_ref()?;
    let source_path = info.identity.source_path.clone()?;
    let parse = |s: &Option<String>| {
        s.as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let timing = status.timing.as_ref();
    Some(CopyRow {
        name: snap.name_any(),
        identity: (
            info.identity.username.clone(),
            info.identity.hostname.clone(),
            source_path,
        ),
        start_time: timing.and_then(|t| parse(&t.start_time)),
        end_time: timing.and_then(|t| parse(&t.end_time)),
        pinned: snap.spec.pin,
    })
}

/// A [`SnapshotLike`] view over a [`CopyRow`] with a resolved end time, so the
/// prune selection runs through the api crate's GFS kernel.
struct RetentionRow<'a> {
    row: &'a CopyRow,
    end: DateTime<Utc>,
}

impl SnapshotLike for RetentionRow<'_> {
    fn end_time(&self) -> DateTime<Utc> {
        self.end
    }
    fn id(&self) -> &str {
        &self.row.name
    }
    fn pinned(&self) -> bool {
        self.row.pinned
    }
}

/// `pruning: retention` selection: bucket the copy rows PER IDENTITY and run
/// the shared GFS kernel ([`kopiur_api::select_kept`]) over each bucket —
/// `keepDaily: 7` keeps 7 per identity, exactly like policy retention. Rows
/// with no parseable end time are conservatively kept (never delete on
/// missing data). Returns the CR names to delete, sorted.
pub fn retention_prune_names(rows: &[CopyRow], retention: &Retention) -> Vec<String> {
    let mut buckets: BTreeMap<&IdentityTriple, Vec<RetentionRow<'_>>> = BTreeMap::new();
    for row in rows {
        let Some(end) = row.end_time else {
            continue; // no bucketing key ⇒ never prune it
        };
        buckets
            .entry(&row.identity)
            .or_default()
            .push(RetentionRow { row, end });
    }
    let mut delete: Vec<String> = buckets
        .values()
        .flat_map(|bucket| select_kept(bucket, retention).delete)
        .collect();
    delete.sort();
    delete
}

/// `pruning: mirrorSource` selection: copy rows whose `(identity, startTime)`
/// is ABSENT from the source's complete-snapshot key set. Rows with no
/// parseable start time are conservatively kept; pinned rows are exempt like
/// every mover-initiated prune. Returns the CR names to delete, sorted.
pub fn mirror_prune_names(rows: &[CopyRow], source_keys: &BTreeSet<SnapKey>) -> Vec<String> {
    let mut delete: Vec<String> = rows
        .iter()
        .filter(|r| !r.pinned)
        .filter_map(|r| {
            let start = r.start_time?;
            (!source_keys.contains(&(r.identity.clone(), start))).then(|| r.name.clone())
        })
        .collect();
    delete.sort();
    delete
}

// --- kube executors ----------------------------------------------------------
