//! The pure catalog decision: dedup keys, the row model, and [`plan_catalog`]
//! (create / expire under `retain` bounds and listing coverage).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::common::CatalogRetain;
use kopiur_api::repository::RepositoryRoute;
use kopiur_api::{Origin, Snapshot};
use kopiur_kopia::{SnapshotListEntry, SnapshotSource};

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};

use super::{ListingCoverage, PlacementHost};

/// The dedup key for a discovered snapshot: `(Repository CR UID, kopiaSnapshotID)`
/// (ADR §2.1).
pub fn catalog_dedup_key(repo_uid: &str, snapshot_id: &str) -> (String, String) {
    (repo_uid.to_string(), snapshot_id.to_string())
}

/// The kopia identity a snapshot was taken under, as the canonical
/// `username@hostname:path` string `catalog.retain.perIdentity` groups by.
pub fn identity_key(source: &SnapshotSource) -> String {
    identity_key_parts(&source.user_name, &source.host, &source.path)
}

/// The one formatter behind [`identity_key`] AND a materialized row's identity
/// ([`rows_for`]), so a listing entry and the row it produced can never key into
/// different `perIdentity` buckets.
pub fn identity_key_parts(user: &str, host: &str, path: &str) -> String {
    format!("{user}@{host}:{path}")
}
/// A materialized discovered row (one `origin: discovered` `Snapshot` CR of this
/// repository), as the planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogRow {
    /// Namespace the CR lives in.
    pub namespace: String,
    /// CR name.
    pub name: String,
    /// The kopia snapshot id (from the `snapshot-id` label).
    pub snapshot_id: String,
    /// The snapshot's end time (from `status.timing.endTime`), used for
    /// per-identity ordering. Rows written before timing was recorded sort oldest.
    pub end_time: Option<DateTime<Utc>>,
    /// The row's `username@hostname:path` ([`identity_key_parts`], from
    /// `status.snapshot.identity`), so a row outside the listing window can be
    /// ranked against its identity's `perIdentity` slots. `None` when the row
    /// records no source path (it is then unranked).
    pub identity: Option<String>,
    /// Read from `status.snapshot.identity`, so the placement pass can classify a
    /// row outside the listing window exactly as it would classify its entry.
    /// `None` when the row carries no identity.
    pub host: Option<PlacementHost>,
}

/// What a scan decided: entries to materialize and rows to expire.
#[derive(Debug, Default)]
pub struct CatalogPlan<'a> {
    /// Listing entries that need a discovered `Snapshot` CR created.
    pub create: Vec<&'a SnapshotListEntry>,
    /// Existing rows to delete (namespace, name). Deleting a row never touches
    /// the kopia snapshot (discovered rows are forced `Retain`).
    pub expire: Vec<(String, String)>,
}

/// Decide creations and expiries. Pure — see the module docs for the rules.
///
/// `foreign_ignored_ids` (M4, multi-cluster shared repo: [`plan_placements`](super::plan_placements)'s
/// [`PlacementPass::foreign_ignored_ids`](super::PlacementPass::foreign_ignored_ids)) is filtered in the exact same spot as
/// `produced_ids`: a `ForeignIgnored`-decided entry is never eligible, so it never
/// consumes a `retain.perIdentity` slot, and — because it still appears in `listing`
/// (only `eligible` excludes it, not `listing`/`listed`) — any PRE-EXISTING discovered
/// row for it expires, on the exact same terms as any other row.
///
/// `row_foreign_ignored_ids` ([`PlacementPass::row_foreign_ignored_ids`](super::PlacementPass::row_foreign_ignored_ids)) is the same
/// decision for rows OUTSIDE the listing window, classified from the row's own
/// recorded hostname — so under `Capped`/`Partial` coverage a foreign row the window
/// cannot see expires exactly as it would under a complete listing.
///
/// The keep-set is built in two steps:
///
/// 1. **Window**: exactly as always — the most-recent `perIdentity` eligible listing
///    entries per identity ([`window_keep`]).
/// 2. **Out-of-window rows** (a row whose id is not in the FULL `listing`): kept only
///    when [`coverage`](ListingCoverage) cannot prove the snapshot gone, it is not
///    produced/foreign-ignored, it is within `maxAgeDays` by its own end time, and
///    — under `Capped` only — its identity still has a `perIdentity` slot the
///    window left free ([`out_of_window_candidates`], [`fill_row_slots`],
///    [`row_rank_cap`]). They can never displace a window keep, and under
///    `Partial` they are never ranked at all.
///
/// Every row whose id is not kept expires.
#[allow(clippy::too_many_arguments)]
pub fn plan_catalog<'a>(
    rows: &[CatalogRow],
    produced_ids: &BTreeSet<String>,
    foreign_ignored_ids: &BTreeSet<String>,
    row_foreign_ignored_ids: &BTreeSet<String>,
    listing: &'a [SnapshotListEntry],
    coverage: &ListingCoverage,
    retain: Option<&CatalogRetain>,
    now: DateTime<Utc>,
) -> CatalogPlan<'a> {
    let bounds = RetainBounds::new(retain, now);
    let window = window_keep(listing, produced_ids, foreign_ignored_ids, &bounds);

    let mut keep: BTreeMap<&str, Kept<'a>> = BTreeMap::new();
    for e in window.values().flatten() {
        keep.insert(e.id.as_str(), Kept::Entry(e));
    }

    let listed: BTreeSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    let row_filter = RowFilter {
        produced_ids,
        foreign_ignored_ids,
        row_foreign_ignored_ids,
        coverage,
        bounds: &bounds,
    };
    let candidates = out_of_window_candidates(rows, &listed, &row_filter);
    for id in fill_row_slots(candidates, &window, row_rank_cap(coverage, &bounds)) {
        keep.insert(id, Kept::Row);
    }

    let have: BTreeSet<&str> = rows.iter().map(|r| r.snapshot_id.as_str()).collect();
    let mut create: Vec<&SnapshotListEntry> = keep
        .values()
        .filter_map(|k| match k {
            Kept::Entry(e) => (!have.contains(e.id.as_str())).then_some(*e),
            Kept::Row => None,
        })
        .collect();
    // Newest-first creation order so a creation interrupted mid-batch has
    // materialized the most useful rows first.
    create.sort_by_key(|e| std::cmp::Reverse(e.end_time));

    // Every row whose id is not kept: in the listing but outside the window
    // keep-set (aged out, over the cap, produced, foreign-ignored), or out of the
    // window and either proven gone or beyond retain. All duplicate rows of a
    // kept id survive together.
    let expire = rows
        .iter()
        .filter(|r| !keep.contains_key(r.snapshot_id.as_str()))
        .map(|r| (r.namespace.clone(), r.name.clone()))
        .collect();

    CatalogPlan { create, expire }
}

/// Why a snapshot id is in [`plan_catalog`]'s keep-set. Only a listing entry can
/// be materialized, so `create` draws from [`Kept::Entry`] alone.
enum Kept<'a> {
    /// An eligible listing entry inside the window keep-set.
    Entry(&'a SnapshotListEntry),
    /// An existing row outside the window that could not be expired.
    Row,
}

/// `spec.catalog.retain`, resolved once per plan.
struct RetainBounds {
    /// `maxAgeDays` (only values ≥ 1 bound anything).
    max_age: Option<chrono::Duration>,
    /// `perIdentity` (negative values are ignored; `None` = unlimited).
    per_identity: Option<usize>,
    /// The plan's clock.
    now: DateTime<Utc>,
}

impl RetainBounds {
    fn new(retain: Option<&CatalogRetain>, now: DateTime<Utc>) -> Self {
        RetainBounds {
            max_age: retain
                .and_then(|r| r.max_age_days)
                .filter(|d| *d >= 1)
                .map(chrono::Duration::days),
            per_identity: retain
                .and_then(|r| r.per_identity)
                .filter(|n| *n >= 0)
                .map(|n| n as usize),
            now,
        }
    }

    /// Within `maxAgeDays` of `now` (strictly, as the window filter always was).
    fn within_age(&self, end_time: DateTime<Utc>) -> bool {
        self.max_age.is_none_or(|a| end_time + a > self.now)
    }
}

/// Step 1 of [`plan_catalog`]: the most-recent `perIdentity` eligible listing
/// entries per identity (eligible = not produced, not foreign-ignored, within
/// `maxAgeDays`). Keyed by [`identity_key`], so [`fill_row_slots`] can see how
/// many slots each identity already used.
fn window_keep<'a>(
    listing: &'a [SnapshotListEntry],
    produced_ids: &BTreeSet<String>,
    foreign_ignored_ids: &BTreeSet<String>,
    bounds: &RetainBounds,
) -> BTreeMap<String, Vec<&'a SnapshotListEntry>> {
    let mut by_identity: BTreeMap<String, Vec<&SnapshotListEntry>> = BTreeMap::new();
    for e in listing
        .iter()
        .filter(|e| !produced_ids.contains(&e.id))
        .filter(|e| !foreign_ignored_ids.contains(&e.id))
        .filter(|e| bounds.within_age(e.end_time))
    {
        by_identity
            .entry(identity_key(&e.source))
            .or_default()
            .push(e);
    }
    for entries in by_identity.values_mut() {
        entries.sort_by_key(|e| std::cmp::Reverse(e.end_time));
        entries.truncate(bounds.per_identity.unwrap_or(entries.len()));
    }
    by_identity
}

/// What an out-of-window row must pass to stay a keep candidate.
struct RowFilter<'p> {
    produced_ids: &'p BTreeSet<String>,
    foreign_ignored_ids: &'p BTreeSet<String>,
    row_foreign_ignored_ids: &'p BTreeSet<String>,
    coverage: &'p ListingCoverage,
    bounds: &'p RetainBounds,
}

impl RowFilter<'_> {
    fn admits(&self, row: &CatalogRow) -> bool {
        let id = row.snapshot_id.as_str();
        !self.produced_ids.contains(id)
            && !self.foreign_ignored_ids.contains(id)
            && !self.row_foreign_ignored_ids.contains(id)
            // No recorded end time: its age cannot be proven, so it passes.
            && row.end_time.is_none_or(|t| self.bounds.within_age(t))
            && presence_unrefuted(self.coverage, id)
    }
}

/// `true` unless `coverage` PROVES the snapshot `id` is gone from the repository.
/// Only ever asked about ids absent from the listing window.
fn presence_unrefuted(coverage: &ListingCoverage, id: &str) -> bool {
    match coverage {
        // Absent from a complete listing = deleted repository-side.
        ListingCoverage::Complete => false,
        // `false` is exact; a rare false-positive `true` only keeps a row.
        ListingCoverage::Capped { present } => present.contains(id),
        // Membership unknown: cannot prove it gone.
        ListingCoverage::Partial { .. } => true,
    }
}

/// Rows whose id is not in the full listing, collapsed to ONE row per snapshot id
/// (the newest `end_time`, so duplicates share a single slot), filtered through
/// [`RowFilter::admits`].
fn out_of_window_candidates<'r>(
    rows: &'r [CatalogRow],
    listed: &BTreeSet<&str>,
    filter: &RowFilter<'_>,
) -> Vec<&'r CatalogRow> {
    let mut newest: BTreeMap<&str, &CatalogRow> = BTreeMap::new();
    for r in rows
        .iter()
        .filter(|r| !listed.contains(r.snapshot_id.as_str()))
    {
        let slot = newest.entry(r.snapshot_id.as_str()).or_insert(r);
        if r.end_time > slot.end_time {
            *slot = r;
        }
    }
    newest.into_values().filter(|r| filter.admits(r)).collect()
}

/// The `perIdentity` cap out-of-window rows are ranked against, per coverage.
///
/// Ranking a row against its identity's window keeps is only sound when the
/// window IS that identity's newest-first prefix — then "the slots the window
/// left free" really are the next-newest snapshots. That holds for `Capped`
/// (only a mover that orders its window fairly ships a digest).
///
/// Under `Partial` it does not: an old mover's window is kopia's oldest-first
/// per-source slice, and absent rows can't be refuted, so ranking would expire
/// rows for NEWER, still-present snapshots while keeping older ones (#476
/// review). There `perIdentity` stops at the window; `maxAgeDays`, decided from
/// each row's own end time, still bounds out-of-window rows.
fn row_rank_cap(coverage: &ListingCoverage, bounds: &RetainBounds) -> Option<usize> {
    match coverage {
        // No out-of-window row is ever a candidate under Complete.
        ListingCoverage::Complete | ListingCoverage::Capped { .. } => bounds.per_identity,
        ListingCoverage::Partial { .. } => None,
    }
}

/// Step 2 of [`plan_catalog`]: candidate rows take only the `perIdentity` slots
/// the window left for their identity, newest end time first (ties by id). A row
/// with no identity cannot be ranked, so it is kept without consuming a slot.
fn fill_row_slots<'r>(
    candidates: Vec<&'r CatalogRow>,
    window: &BTreeMap<String, Vec<&SnapshotListEntry>>,
    per_identity: Option<usize>,
) -> Vec<&'r str> {
    let mut by_identity: BTreeMap<Option<&str>, Vec<&CatalogRow>> = BTreeMap::new();
    for r in candidates {
        by_identity
            .entry(r.identity.as_deref())
            .or_default()
            .push(r);
    }
    let mut kept = Vec::new();
    for (identity, mut rows) in by_identity {
        let free = match identity {
            None => usize::MAX,
            Some(key) => {
                let used = window.get(key).map_or(0, Vec::len);
                per_identity.map_or(usize::MAX, |n| n.saturating_sub(used))
            }
        };
        rows.sort_by(|a, b| {
            b.end_time
                .cmp(&a.end_time)
                .then_with(|| a.snapshot_id.cmp(&b.snapshot_id))
        });
        kept.extend(rows.into_iter().take(free).map(|r| r.snapshot_id.as_str()));
    }
    kept
}

/// Extract this repository's discovered rows from a `Snapshot` LIST (rows carry
/// the `(repository-uid, snapshot-id)` labels). `route` reads their recorded
/// identities back to the policy's ([`PlacementHost`]). Pure.
pub fn rows_for(
    route: &RepositoryRoute,
    repo_uid: &str,
    snapshots: &[Snapshot],
) -> Vec<CatalogRow> {
    snapshots
        .iter()
        .filter_map(|s| {
            let labels = s.labels();
            if labels.get(ORIGIN_LABEL).map(String::as_str)
                != Some(Origin::Discovered.label_value())
            {
                return None;
            }
            if labels.get(REPOSITORY_UID_LABEL).map(String::as_str) != Some(repo_uid) {
                return None;
            }
            let id = labels.get(SNAPSHOT_ID_LABEL)?.clone();
            let end_time = s
                .status
                .as_ref()
                .and_then(|st| st.timing.as_ref())
                .and_then(|t| t.end_time.as_deref())
                .and_then(kopiur_api::common::parse_rfc3339_utc);
            let recorded = s
                .status
                .as_ref()
                .and_then(|st| st.snapshot.as_ref())
                .map(|i| &i.identity);
            let identity = recorded.and_then(|i| {
                i.source_path
                    .as_deref()
                    .map(|path| identity_key_parts(&i.username, &i.hostname, path))
            });
            Some(CatalogRow {
                namespace: s.namespace().unwrap_or_default(),
                name: s.name_any(),
                snapshot_id: id,
                end_time,
                identity,
                host: recorded.map(|i| PlacementHost::of(route, i)),
            })
        })
        .collect()
}
