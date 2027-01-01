//! The pure pruning selections over copy CRs: `retention` (GFS per identity)
//! and `mirrorSource` (rows whose source snapshot is gone).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kopiur_api::common::Retention;
#[cfg(doc)]
use kopiur_api::consts::SNAPSHOT_REPLICATION_LABEL;
use kopiur_api::consts::SNAPSHOT_REPLICATION_NAME_ANNOTATION;
use kopiur_api::retention::{SnapshotLike, select_kept};
use kopiur_api::snapshot::Snapshot;

use super::{IdentityTriple, SnapKey};

/// The prune-relevant view of one copy CR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRow {
    /// The CR name (what a prune deletes).
    pub name: String,
    /// The recorded manifest id, `status.snapshot.kopiaSnapshotID`.
    pub snapshot_id: String,
    /// The identity triple from `status.snapshot.identity`.
    pub identity: IdentityTriple,
    /// Parsed `status.timing.startTime` — the mirror-source correlation key.
    pub start_time: Option<DateTime<Utc>>,
    /// Parsed `status.timing.endTime` — the GFS bucketing key.
    pub end_time: Option<DateTime<Utc>>,
    /// `spec.pin`: pinned rows are exempt from EVERY mover-initiated prune.
    pub pinned: bool,
    /// `status.copiedFrom.unreadableEntries`: what the copy is known to lack.
    pub unreadable: u32,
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
        snapshot_id: info.kopia_snapshot_id.clone(),
        identity: (
            info.identity.username.clone(),
            info.identity.hostname.clone(),
            source_path,
        ),
        start_time: timing.and_then(|t| parse(&t.start_time)),
        end_time: timing.and_then(|t| parse(&t.end_time)),
        pinned: snap.spec.pin,
        unreadable: status
            .copied_from
            .as_ref()
            .and_then(|c| c.unreadable_entries)
            .unwrap_or(0),
    })
}

/// **Pure.** Whether a copy CR that matched `repl_name`'s label is really one
/// of its copies.
///
/// The label ([`SNAPSHOT_REPLICATION_LABEL`]) holds
/// [`label_value`](kopiur_api::naming::label_value) of the replication name,
/// which is bounded to 63 characters and so not unique: a replication with a
/// long name and one whose name IS the first's bounded value stamp the same
/// label, and with one destination repository the prune LIST returns both
/// sets. Pruning deletes, so each row is also checked against the name it
/// records ([`SNAPSHOT_REPLICATION_NAME_ANNOTATION`], stamped at creation by
/// [`super::build_copy_snapshot`]):
///
/// - the row records a name: it must be `repl_name`;
/// - it records none (a copy written before the annotation existed, or one
///   whose annotation was removed): the label is all there is. It is trusted
///   only when it is `repl_name` VERBATIM — the name fits a label unhashed, so
///   the row was stamped for exactly this name. A hashed label on a row that
///   names no replication could be anyone's, and the row is left alone.
///
/// The same rule the policy and schedule cascades apply to their children.
pub fn copy_owned_by(snap: &Snapshot, repl_name: &str) -> bool {
    use kube::ResourceExt;
    match snap.annotations().get(SNAPSHOT_REPLICATION_NAME_ANNOTATION) {
        Some(recorded) => recorded == repl_name,
        None => kopiur_api::naming::label_value(repl_name) == repl_name,
    }
}

/// The prune-relevant rows of the copies in `copies` that `repl_name` owns
/// ([`copy_owned_by`]). **Pure**: the whole decision between "the LIST
/// returned it" and "pruning may consider it".
pub fn owned_copy_rows(copies: &[Snapshot], repl_name: &str) -> Vec<CopyRow> {
    copies
        .iter()
        .filter(|s| copy_owned_by(s, repl_name))
        .filter_map(copy_row_from_snapshot)
        .collect()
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
