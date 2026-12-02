//! Grandfather-father-son (GFS) retention selection (ADR §4.4).
//!
//! `SnapshotPolicy.spec.retention` is the **only** successful-retention driver
//! (SKILL "Retention is GFS-only"). The operator periodically runs this selection
//! over the `Snapshot` CRs for one `(identity, source)` tuple and deletes the CRs
//! that fall outside the kept set; each deleted CR's `deletionPolicy` then governs
//! the snapshot (§4.5). This module is the pure selection kernel — no kube types,
//! no clock — so it's unit-testable with lightweight fakes.
//!
//! ## Algorithm (ADR-0001 §4.4, steps 2–4)
//!
//! 1. Sort candidates by end time, newest first.
//! 2. Apply buckets in order: `keepLatest`, `keepHourly`, `keepDaily`,
//!    `keepWeekly`, `keepMonthly`, `keepAnnual`.
//!    - `keepLatest: N` keeps the N newest backups outright.
//!    - Each time bucket keeps the **most recent** backup within each distinct
//!      period (hour / day / ISO-week / month / year), up to its count `N`,
//!      walking newest→oldest.
//! 3. A backup kept by **any** bucket survives (union). Everything else is deleted.
//!
//! This is deliberately *not* a flat count: a backup that is the newest of its
//! year is held by `keepAnnual` even if hundreds of newer dailies exist — the
//! exact case a flat cap would silently drop (ADR §4.4 "Why not flat-count").
//!
//! ## Empty-policy semantics
//!
//! An all-`None` [`Retention`] selects **no** buckets, so the kept set is empty and
//! every backup is marked for deletion. The caller (controller) is responsible for
//! only invoking GFS when a retention policy is actually configured; this function
//! reports faithfully what the given policy implies. This is documented and tested.

use crate::common::Retention;
use chrono::{DateTime, Datelike, Utc};
use std::collections::BTreeSet;

/// Anything that can stand in for a `Snapshot` during retention selection. Kept tiny
/// so tests use trivial fakes instead of constructing full `Snapshot` CRs.
pub trait SnapshotLike {
    /// The snapshot's completion time — the GFS bucketing key (ADR §4.4 step 2).
    fn end_time(&self) -> DateTime<Utc>;
    /// A stable identifier (kopia snapshot ID or CR name) used in the result sets.
    fn id(&self) -> &str;
    /// Whether this snapshot is pinned (`Snapshot.spec.pin`, ADR-0005 §13(c)). A
    /// pinned snapshot is exempt from GFS retention: [`select_kept`] never places it
    /// in `delete`, regardless of the policy. Defaults `false` so existing impls
    /// (and discovered snapshots) keep their behavior.
    fn pinned(&self) -> bool {
        false
    }
}

/// The outcome of a GFS selection: which ids to keep and which to delete. Both are
/// returned explicitly so callers never have to recompute the complement.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeptSet {
    /// Ids retained by at least one bucket.
    pub keep: Vec<String>,
    /// Ids selected by no bucket — eligible for pruning.
    pub delete: Vec<String>,
}

/// Calendar period a timestamp falls in, used to deduplicate "one per period."
/// Distinct values mean distinct periods; comparing these is how each bucket keeps
/// the newest entry per period.
fn hour_key(t: DateTime<Utc>) -> (i32, u32, u32) {
    (t.year(), t.ordinal(), t.hour())
}
fn day_key(t: DateTime<Utc>) -> (i32, u32) {
    (t.year(), t.ordinal())
}
fn week_key(t: DateTime<Utc>) -> (i32, u32) {
    let iso = t.iso_week();
    (iso.year(), iso.week())
}
fn month_key(t: DateTime<Utc>) -> (i32, u32) {
    (t.year(), t.month())
}
fn year_key(t: DateTime<Utc>) -> i32 {
    t.year()
}

use chrono::Timelike;

/// Walk `sorted` (newest→oldest) and collect the index of the newest entry in each
/// distinct period, stopping once `count` periods have been kept.
fn keep_per_period<K, F>(
    sorted: &[usize],
    times: &[DateTime<Utc>],
    count: usize,
    key: F,
) -> Vec<usize>
where
    K: Ord,
    F: Fn(DateTime<Utc>) -> K,
{
    let mut kept = Vec::new();
    let mut seen: BTreeSet<K> = BTreeSet::new();
    for &idx in sorted {
        if kept.len() >= count {
            break;
        }
        let k = key(times[idx]);
        if seen.insert(k) {
            // First (= newest, since sorted desc) entry in this period.
            kept.push(idx);
        }
    }
    kept
}

/// Select the GFS-kept set from `backups` under `policy` (ADR §4.4).
///
/// Returns a [`KeptSet`] partitioning every input id into `keep`/`delete`. Input
/// order is irrelevant; `keep` is returned newest-first, `delete` newest-first too.
/// Ties on `end_time` are broken by id for determinism.
///
/// ```
/// use chrono::{DateTime, TimeZone, Utc};
/// use kopiur_api::{select_kept, SnapshotLike};
/// use kopiur_api::common::Retention;
///
/// // A trivial fake honoring SnapshotLike — no kube CRs needed for selection.
/// struct Snap { id: String, end: DateTime<Utc> }
/// impl SnapshotLike for Snap {
///     fn end_time(&self) -> DateTime<Utc> { self.end }
///     fn id(&self) -> &str { &self.id }
/// }
/// let day = |d: u32| Utc.with_ymd_and_hms(2026, 5, d, 2, 0, 0).single().unwrap();
/// let snaps = vec![
///     Snap { id: "d24".into(), end: day(24) },
///     Snap { id: "d23".into(), end: day(23) },
///     Snap { id: "d22".into(), end: day(22) },
/// ];
///
/// // keepDaily: 2 — keep the newest per day for the 2 newest days; prune the rest.
/// let policy: Retention =
///     serde_json::from_value(serde_json::json!({ "keepDaily": 2 })).unwrap();
/// let kept = select_kept(&snaps, &policy);
/// assert_eq!(kept.keep, vec!["d24", "d23"]); // newest-first
/// assert_eq!(kept.delete, vec!["d22"]);
/// ```
pub fn select_kept<T: SnapshotLike>(backups: &[T], policy: &Retention) -> KeptSet {
    if backups.is_empty() {
        return KeptSet::default();
    }

    let times: Vec<DateTime<Utc>> = backups.iter().map(|b| b.end_time()).collect();

    // Indices sorted by end_time descending; id as a deterministic tiebreaker.
    let mut order: Vec<usize> = (0..backups.len()).collect();
    order.sort_by(|&a, &b| {
        times[b]
            .cmp(&times[a])
            .then_with(|| backups[a].id().cmp(backups[b].id()))
    });

    let mut keep_idx: BTreeSet<usize> = BTreeSet::new();

    // keepLatest: the N newest outright.
    if let Some(n) = policy.keep_latest {
        for &idx in order.iter().take(n as usize) {
            keep_idx.insert(idx);
        }
    }
    if let Some(n) = policy.keep_hourly {
        keep_idx.extend(keep_per_period(&order, &times, n as usize, hour_key));
    }
    if let Some(n) = policy.keep_daily {
        keep_idx.extend(keep_per_period(&order, &times, n as usize, day_key));
    }
    if let Some(n) = policy.keep_weekly {
        keep_idx.extend(keep_per_period(&order, &times, n as usize, week_key));
    }
    if let Some(n) = policy.keep_monthly {
        keep_idx.extend(keep_per_period(&order, &times, n as usize, month_key));
    }
    if let Some(n) = policy.keep_annual {
        keep_idx.extend(keep_per_period(&order, &times, n as usize, year_key));
    }

    let mut keep = Vec::new();
    let mut delete = Vec::new();
    for &idx in &order {
        // A pinned snapshot is exempt from GFS retention (ADR-0005 §13(c)): it always
        // survives a prune even when no bucket selected it — kopia would also refuse to
        // expire it. Kept newest-first alongside bucket-kept ids.
        if keep_idx.contains(&idx) || backups[idx].pinned() {
            keep.push(backups[idx].id().to_string());
        } else {
            delete.push(backups[idx].id().to_string());
        }
    }
    KeptSet { keep, delete }
}

// --- the population, and how it is bucketed ---------------------------------

/// A minimal view of a `Snapshot` for retention selection: its CR name (the id
/// used in delete decisions) and its snapshot end time (the GFS bucketing key).
///
/// `Clone` so the adoption retention gate (adoption inv. 8) can union these
/// views with candidate views without re-deriving them from the CRs.
#[derive(Debug, Clone)]
pub struct SnapshotRetentionView {
    /// CR name — the stable id returned in the kept/delete sets.
    pub name: String,
    /// Snapshot completion time (from `status.snapshot`/`status.timing`).
    pub end_time: DateTime<Utc>,
    /// Whether the `Snapshot` is pinned (`spec.pin`, ADR-0005 §13(c)) — exempt
    /// from GFS retention (never selected for deletion).
    pub pinned: bool,
}

impl SnapshotLike for SnapshotRetentionView {
    fn end_time(&self) -> DateTime<Utc> {
        self.end_time
    }
    fn id(&self) -> &str {
        &self.name
    }
    fn pinned(&self) -> bool {
        self.pinned
    }
}

/// Build a retention view from a `Snapshot` CR, using `status.timing.endTime`
/// (falling back to the CR creation timestamp). Returns `None` if the backup is
/// not in a terminal successful state — only successful snapshots participate in
/// GFS (failures are bounded separately by `failedJobsHistoryLimit`).
///
/// Lives in `kopiur-api` rather than in the controller because the web UI's
/// "would retention keep this?" preview has to select the same population the
/// prune does. A preview built from a different population is not a preview: one
/// that admitted `Deleting` rows, or dropped rows whose `endTime` was missing,
/// answers about a set the operator will never evaluate.
pub fn retention_view(b: &crate::Snapshot) -> Option<SnapshotRetentionView> {
    use crate::SnapshotPhase;
    let status = b.status.as_ref()?;
    // Exhaustive, not `!= Succeeded`: GFS membership is a CLASSIFICATION whose
    // "no" side spans four unrelated meanings (in-flight, failed, deduped,
    // foreign). A new phase silently defaulting to "not retention-governed"
    // would quietly stop protecting a real restore point, so the compiler asks
    // here first. Deliberately NOT `is_terminal()`: `Discovered`/`Unchanged`
    // are terminal but must not claim a GFS bucket.
    let participates_in_gfs = status.phase.as_ref().is_some_and(|p| match p {
        SnapshotPhase::Succeeded => true,
        // `Unchanged` owns no manifest, so it must never displace one that
        // exists; `Discovered` is bounded by the catalog, not by this policy's
        // retention; the rest are not terminal successes at all.
        SnapshotPhase::Unchanged
        | SnapshotPhase::Discovered
        | SnapshotPhase::Pending
        | SnapshotPhase::Running
        | SnapshotPhase::Failed
        | SnapshotPhase::Deleting => false,
        // Never let a phase this build cannot read enter a set whose losers get
        // DELETED from the repository.
        SnapshotPhase::Unknown(_) => false,
    });
    if !participates_in_gfs {
        return None;
    }
    // PROVENANCE (defense in depth): a `Succeeded` row only participates in GFS
    // when it carries CONTROLLER-WRITTEN provenance (`status.snapshot`, the kopia
    // id the operator produced or adopted). This closes the phantom-Succeeded
    // displacement even if a phase were ever pinned without one — a forged bare
    // `origin: adopted` label whose creationTimestamp fallback would otherwise
    // claim a GFS bucket and displace a real snapshot into the retention delete
    // set. Every genuine produced/adopted row has `status.snapshot`.
    status.snapshot.as_ref()?;
    let end_time = status
        .timing
        .as_ref()
        .and_then(|t| t.end_time.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            // metadata.creationTimestamp is a k8s-openapi `Time` wrapping a
            // jiff `Timestamp`; convert via unix seconds to chrono.
            b.metadata
                .creation_timestamp
                .as_ref()
                .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        })?;
    Some(SnapshotRetentionView {
        name: b.metadata.name.clone().unwrap_or_default(),
        end_time,
        // A pinned Snapshot is exempt from GFS pruning (ADR-0005 §13(c)).
        // `spec.pin` is what the user asked for and what the prune reads;
        // `status.pinned` is what kopia currently holds, and during an unpin the
        // two disagree — reading status there would promise a keep the next
        // prune will not honor.
        pinned: b.spec.pin,
    })
}

/// **Pure.** The retention bucket a `Snapshot` belongs to.
///
/// One bucket per distinct backup source, so GFS keeps `keepDaily` days *of
/// each PVC* rather than `keepDaily` snapshots across all of them. Empty for an
/// un-fanned Snapshot, which is what makes a single-source policy one bucket
/// and therefore unchanged.
///
/// **Multi-repo fan-out (#368):** while the policy is CURRENTLY multi-repo
/// (`policy_is_multi`), the key also carries the child's mint-time repository
/// pin (`spec.repository`, normalized at mint), so GFS keeps `keepDaily` days
/// per (source, repository) — the N repositories are independent captures and
/// must retain independently. The repo component comes from the SPEC pin ONLY
/// (never `status.resolved` — a status-derived key would flap with backfills),
/// and applies ONLY while the policy is multi-repo:
///
/// - single-repo policy (including after a multi→single edit): source-only
///   buckets, byte-identical to today. Old pinned children merge back into the
///   flat buckets — a documented TRANSIENT GFS mixing (the surviving repo's
///   rows and the removed repo's leftovers compete in one bucket) that
///   self-resolves as the removed repo's rows age out of every keep window.
/// - multi-repo policy: (source, pin) buckets. Rows with NO pin (pre-feature
///   children minted before the single→multi edit) land in the ""-repo bucket
///   and age out; the policy reconciler's spec-pin backfill converges them into
///   their real buckets first, so the ""-bucket is a shrinking transition set,
///   not a steady state.
pub fn retention_group_key(b: &crate::Snapshot, policy_is_multi: bool) -> String {
    let source = match b.spec.source.as_ref().map(|s| &s.target) {
        Some(crate::SnapshotSourceTarget::Pvc(t)) => {
            format!("pvc/{}/{}", t.namespace, t.name)
        }
        None => String::new(),
    };
    if !policy_is_multi {
        return source;
    }
    let repo = b
        .spec
        .repository
        .as_ref()
        .map(|r| crate::common::repo_key(r, b.metadata.namespace.as_deref().unwrap_or_default()))
        .unwrap_or_default();
    // '\n' can appear in neither component (DNS names / repo keys), so the
    // joined key is injective over (source, repo).
    format!("{source}\n{repo}")
}

/// **Pure.** The GFS population of `backups`, bucketed exactly as a prune would
/// bucket it.
///
/// This is the one place the *shape* of a retention run is decided:
/// [`retention_view`] filters the population and `retention_group_key` splits
/// it. `backups_to_delete` runs `select_kept` over these buckets and returns the
/// losers; the web UI runs the same `select_kept` over the same buckets and asks
/// whether one id is a winner. Sharing this means a preview cannot answer about
/// a set the operator will never evaluate.
///
/// Terminating rows are excluded (#382 C1): with the population served from a
/// reflector store, an externally-deleted-but-still-cached NEWER snapshot must
/// not claim a keep slot and push a LIVE row into the delete set.
pub fn retention_buckets(
    backups: &[&crate::Snapshot],
    policy_is_multi: bool,
) -> std::collections::BTreeMap<String, Vec<SnapshotRetentionView>> {
    let mut buckets: std::collections::BTreeMap<String, Vec<SnapshotRetentionView>> =
        std::collections::BTreeMap::new();
    for b in backups {
        if b.metadata.deletion_timestamp.is_some() {
            continue;
        }
        if let Some(v) = retention_view(b) {
            buckets
                .entry(retention_group_key(b, policy_is_multi))
                .or_default()
                .push(v);
        }
    }
    buckets
}

#[cfg(test)]
mod tests;
