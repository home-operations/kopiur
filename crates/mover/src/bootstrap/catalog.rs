//! The bootstrap catalog pipeline (pure): foreign-snapshot prefilter, fair
//! window ordering + cap, membership digest, logical-bytes accounting, and the
//! per-entry slimming that keeps the result `ConfigMap` under etcd's limit.

use std::collections::BTreeMap;

use kopiur_api::backend::ServerLogin;
use kopiur_api::identity::decode_login_path;
use kopiur_api::recorded::{
    KOPIUR_META_TAG, MetaTagDecode, decode_meta_tag, encode_meta_tag, truncate_utf8,
};
use kopiur_api::{HostClass, classify_hostname};
use kopiur_kopia::{SnapshotListEntry, SnapshotSource};

use crate::digest::{DIGEST_BUDGET_BYTES, ListedIds, SnapshotIdDigest};

// Doc-link targets only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::{BootstrapResult, enforce_result_size_budget};

/// Default upper bound on snapshot entries returned for materialization (the
/// "window"). Bounds the result `ConfigMap` (etcd's ~1 MiB object limit); a
/// hidden test hook (`BootstrapRepositoryOp::max_returned_snapshots`) can lower
/// it. See [`prepare_catalog_entries`] for the full pipeline:
///
/// - It applies AFTER [`apply_foreign_prefilter`], so a busy foreign peer's
///   snapshots cannot crowd this cluster's own out of the window. A **bare**
///   hostname's entries are never prefiltered (classifying them needs a
///   namespace lookup only the controller can do) and still count against it.
/// - It applies to a FAIRLY ORDERED listing (newest first, round-robin across
///   identities — see `order_for_window`), not to kopia's raw
///   oldest-first-per-source order, so the window holds every identity's
///   newest history (issue #476).
/// - It caps only the per-entry window. The authoritative
///   [`BootstrapResult::snapshot_count`], the membership digest
///   ([`BootstrapResult::listed_ids`]) and [`BootstrapResult::logical_bytes`]
///   all cover the FULL post-prefilter listing, so the controller can still
///   expire rows whose snapshots vanished outside the window. The cap is
///   surfaced via [`BootstrapResult::snapshots_truncated`] (never silent).
pub const MAX_RETURNED_SNAPSHOTS: usize = 1000;

/// The materialization window size for one bootstrap run: the work spec's
/// test-only `max_returned_snapshots` override when set (clamped to at least 1
/// — a zero window would return nothing yet still claim a membership digest),
/// else [`MAX_RETURNED_SNAPSHOTS`]. Pure.
pub fn window_cap(max_returned_snapshots: Option<u32>) -> usize {
    match max_returned_snapshots {
        Some(n) => usize::try_from(n).unwrap_or(usize::MAX).max(1),
        None => MAX_RETURNED_SNAPSHOTS,
    }
}

/// The cluster whose snapshots [`apply_foreign_prefilter`] keeps, and how to find an
/// entry's own hostname.
#[derive(Debug, Clone, Copy)]
pub struct ForeignPrefilter<'a> {
    /// `BootstrapRepositoryOp::catalog_foreign_prefilter_cluster`.
    pub cluster: &'a str,
    /// Where a snapshot's own hostname is.
    pub recorded_as: RecordedAs<'a>,
}

impl ForeignPrefilter<'_> {
    fn is_foreign(&self, source: &SnapshotSource) -> bool {
        let foreign_host = |host: &str| match classify_hostname(host, Some(self.cluster)) {
            HostClass::ForeignCluster { .. } => true,
            HostClass::Bare { .. } | HostClass::OwnCluster { .. } => false,
        };
        match self.recorded_as {
            RecordedAs::Policy => foreign_host(&source.host),
            RecordedAs::Login(login) => {
                // The user first: another one's path can have the same shape.
                let ours = source.user_name == login.username() && source.host == login.hostname();
                match decode_login_path(&source.path) {
                    Some((host, _, _)) if ours => foreign_host(&host),
                    Some(_) | None => true,
                }
            }
        }
    }
}

/// Which identity a repository's snapshots are recorded under.
#[derive(Debug, Clone, Copy)]
pub enum RecordedAs<'a> {
    /// Each under its policy's own `username@hostname`.
    Policy,
    /// All under this kopia server login, with the policy's identity in the path.
    Login(&'a ServerLogin),
}

/// Drop listing entries whose hostname classifies
/// [`kopiur_api::HostClass::ForeignCluster`] against `prefilter_cluster` — the
/// controller's `BootstrapRepositoryOp::catalog_foreign_prefilter_cluster`, set only
/// when cluster identity is on AND the effective `catalog.foreignSnapshots` policy is
/// `Ignore`. `None` performs no filtering (repo not in cluster-`Ignore` mode) and
/// returns `listing` unchanged. A **bare** hostname (no `.`) is never dropped here
/// even under a cluster identity — classifying it needs a namespace lookup the mover
/// cannot perform; it reaches the controller and still counts against
/// [`MAX_RETURNED_SNAPSHOTS`], where the identity-aware placement pass decides its
/// fate.
///
/// Under [`RecordedAs::Login`] the hostname to classify is in the path. An entry of
/// another user, or whose path this repository could not have written, is foreign too.
/// Pure.
pub fn apply_foreign_prefilter(
    listing: Vec<SnapshotListEntry>,
    prefilter: Option<ForeignPrefilter<'_>>,
) -> (Vec<SnapshotListEntry>, i64) {
    let Some(prefilter) = prefilter else {
        return (listing, 0);
    };
    let mut kept = Vec::with_capacity(listing.len());
    let mut dropped = 0i64;
    for entry in listing {
        if prefilter.is_foreign(&entry.source) {
            dropped += 1;
        } else {
            kept.push(entry);
        }
    }
    (kept, dropped)
}

/// What [`prepare_catalog_entries`] hands back to `run_bootstrap`: the capped,
/// slimmed materialization window plus everything the controller needs about
/// the FULL post-prefilter listing that the window alone cannot tell it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCatalog {
    /// The materialization window: fairly ordered (see
    /// [`prepare_catalog_entries`]), capped, slimmed.
    pub entries: Vec<SnapshotListEntry>,
    /// `true` when the post-prefilter listing held more than `cap` entries.
    pub truncated: bool,
    /// Entries [`apply_foreign_prefilter`] dropped before anything else ran.
    pub foreign_suffix_dropped: i64,
    /// Membership digest over EVERY post-prefilter id (not just the window) —
    /// `None` only when the listing is past the digest's ceiling.
    pub listed_ids: Option<ListedIds>,
    /// Logical bytes under management over the FULL post-prefilter listing.
    pub logical_bytes: i64,
}

/// Prepare a raw kopia listing for materialization (pure; the kopia listing IO
/// happens before this, in the mover's `run_bootstrap`):
///
/// 1. [`apply_foreign_prefilter`] — first, so a busy foreign peer can never
///    crowd this cluster's own snapshots out of the window.
/// 2. Over the FULL post-prefilter listing: the membership digest
///    ([`SnapshotIdDigest::build`] with the caller's per-run `salt`, issue #476)
///    and [`logical_bytes_under_management`]. Both must see what the cap drops.
/// 3. Order the window fairly (see `order_for_window`), THEN truncate to
///    `cap`. kopia lists grouped by source, OLDEST first within a source, so a
///    bare truncation kept the oldest history of the first-listed identities
///    and starved everything else (the second half of #476).
/// 4. Slim each returned entry (see [`slim_catalog_entry`]).
pub fn prepare_catalog_entries(
    listing: Vec<SnapshotListEntry>,
    prefilter: Option<ForeignPrefilter<'_>>,
    cap: usize,
    salt: u64,
) -> PreparedCatalog {
    let (listing, dropped) = apply_foreign_prefilter(listing, prefilter);
    let listed_ids = SnapshotIdDigest::build(
        listing.iter().map(|e| e.id.as_str()),
        salt,
        DIGEST_BUDGET_BYTES,
    )
    .map(ListedIds::Digest);
    let logical_bytes = logical_bytes_under_management(&listing);
    let mut listing = order_for_window(listing);
    let truncated = listing.len() > cap;
    if truncated {
        listing.truncate(cap);
    }
    // Slim each returned entry to only the fields the controller materializes.
    // The prefilter above needed `source.host`; nothing downstream needs the
    // heavy `rootEntry`/`retentionReason`, so drop them here — this is what
    // actually bounds the result ConfigMap size (see [`slim_catalog_entry`]).
    let entries = listing.into_iter().map(slim_catalog_entry).collect();
    PreparedCatalog {
        entries,
        truncated,
        foreign_suffix_dropped: dropped,
        listed_ids,
        logical_bytes,
    }
}

/// Order a listing so that ANY prefix of it is a fair materialization window
/// (issue #476). Pure and deterministic.
///
/// Each entry is ranked within its identity (`user@host:path`; rank 0 = that
/// identity's newest by `end_time`, ties by `id`), then the whole listing is
/// sorted by `(rank asc, end_time desc, id asc)`. So a prefix of length `k`:
///
/// - round-robins across identities — every identity's newest snapshot comes
///   before any identity's second-newest, so a sparse identity is never
///   starved by dense ones;
/// - holds, for EACH identity, a newest-first prefix of that identity's own
///   history — the controller relies on this to fill `retain.perIdentity`
///   slots from out-of-window rows without ever displacing a window row.
///
/// This is what makes both the count cap and
/// [`enforce_result_size_budget`]'s tail trim drop the highest ranks (oldest
/// history of the busiest identities) first.
fn order_for_window(listing: Vec<SnapshotListEntry>) -> Vec<SnapshotListEntry> {
    use std::cmp::Reverse;
    fn identity(e: &SnapshotListEntry) -> (&str, &str, &str) {
        (&e.source.user_name, &e.source.host, &e.source.path)
    }
    let newest_first = |a: &SnapshotListEntry, b: &SnapshotListEntry| {
        b.end_time.cmp(&a.end_time).then_with(|| a.id.cmp(&b.id))
    };

    // Group by identity, newest first within each, and read the rank off.
    let mut by_identity: Vec<usize> = (0..listing.len()).collect();
    by_identity.sort_by(|&a, &b| {
        identity(&listing[a])
            .cmp(&identity(&listing[b]))
            .then_with(|| newest_first(&listing[a], &listing[b]))
    });
    let mut rank = vec![0usize; listing.len()];
    for pair in by_identity.windows(2) {
        let (prev, cur) = (pair[0], pair[1]);
        if identity(&listing[prev]) == identity(&listing[cur]) {
            rank[cur] = rank[prev] + 1;
        }
    }

    let mut ranked: Vec<(usize, SnapshotListEntry)> = rank.into_iter().zip(listing).collect();
    ranked.sort_by(|(ra, a), (rb, b)| {
        (ra, Reverse(a.end_time), &a.id).cmp(&(rb, Reverse(b.end_time), &b.id))
    });
    ranked.into_iter().map(|(_, e)| e).collect()
}

/// Logical bytes under management: the sum, over each distinct source PATH, of
/// the newest (max `end_time`) snapshot's `stats.total_size`.
///
/// The ONE implementation: the controller re-exports it as
/// `repository::logical_bytes_under_management` and runs it over the window when
/// an old mover supplies no value, so `storageStats.totalSizeBytes` cannot jump
/// between mover versions. Keyed by `source.path` alone (not the full identity);
/// on an equal `end_time` the FIRST-listed entry wins; an out-of-range `u64`
/// saturates to `i64::MAX`, and so does the sum (pinned by
/// `crates/controller/tests/logical_bytes_parity.rs`).
pub fn logical_bytes_under_management(listing: &[SnapshotListEntry]) -> i64 {
    use std::collections::HashMap;
    let mut newest: HashMap<&str, &SnapshotListEntry> = HashMap::new();
    for e in listing {
        let key = e.source.path.as_str();
        match newest.get(key) {
            Some(prev) if prev.end_time >= e.end_time => {}
            _ => {
                newest.insert(key, e);
            }
        }
    }
    newest
        .values()
        .map(|e| i64::try_from(e.stats.total_size).unwrap_or(i64::MAX))
        .fold(0i64, i64::saturating_add)
}

/// Byte cap on the `description` a returned entry carries on the result wire —
/// the controller's `catalog::DESCRIPTION_CAP_BYTES` is defined AS this value, so
/// the wire never carries bytes the CR would drop anyway. Foreign-writer-controlled input.
pub const DESCRIPTION_WIRE_CAP_BYTES: usize = 1024;

/// Byte cap on an UNDECODABLE `kopiur-meta` value carried bounded-verbatim on
/// the wire (see [`normalize_meta_tags`]) so the controller can re-derive the
/// UnsupportedSchema/Malformed classification and aggregate-count it, without a
/// forged multi-MB tag inflating the ConfigMap.
pub(super) const META_TAG_WIRE_CAP_BYTES: usize = 4096;

/// Strip the fields the controller never reads from a materialization entry,
/// keeping only what the catalog consumes (`id`, `source`, `startTime`,
/// `endTime`, `stats.totalSize`, a CAPPED `description`, and the normalized
/// `kopiur-meta` tag). Pure.
///
/// This is what actually bounds the result `ConfigMap` under etcd's ~1 MiB object
/// limit (issue #237): [`MAX_RETURNED_SNAPSHOTS`] caps the *count*, but a full
/// [`SnapshotListEntry`] serializes to ~2 KB — its `rootEntry.summ` carries an
/// **unbounded** per-file `errors` list, plus a `retentionReason` array, a
/// free-form `description`, and (foreign-writer-controlled) `tags` — so ~500
/// real-world entries already blow past 1 MiB and wedge the repository at
/// `Bootstrapped: False`. Slimmed, each entry is a few hundred bytes (+ a
/// bounded description/meta payload), so the 1000-entry cap is size-safe.
pub(super) fn slim_catalog_entry(mut e: SnapshotListEntry) -> SnapshotListEntry {
    if e.description.len() > DESCRIPTION_WIRE_CAP_BYTES {
        e.description = truncate_utf8(&e.description, DESCRIPTION_WIRE_CAP_BYTES).to_string();
    }
    e.root_entry = None;
    e.retention_reason = Vec::new();
    e.tags = normalize_meta_tags(&e.tags);
    e
}

/// Normalize a raw manifest `tags` map for the result wire: raw user tags never
/// ride the ConfigMap — only the `kopiur-meta` payload survives, O(1) per entry.
///
/// - Decodable meta is RE-ENCODED canonically under the bare [`KOPIUR_META_TAG`]
///   key (compact, bounded by construction), which
///   [`kopiur_api::decode_meta_tag`] accepts on the controller side exactly like
///   the raw `tag:`-prefixed key an in-process listing carries — one decoder,
///   two wires.
/// - An undecodable value (newer schema / malformed) rides bounded-verbatim
///   ([`META_TAG_WIRE_CAP_BYTES`]) so the controller re-derives the same
///   classification and aggregate-counts it in its scan summary.
/// - Everything else (user tags, the legacy `tag:kopiur` config tag) is
///   dropped: the catalog never reads them, and they are unbounded input.
pub(super) fn normalize_meta_tags(tags: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    match decode_meta_tag(tags) {
        MetaTagDecode::Absent => BTreeMap::new(),
        MetaTagDecode::Decoded(meta) => {
            BTreeMap::from([(KOPIUR_META_TAG.to_string(), encode_meta_tag(&meta))])
        }
        MetaTagDecode::UnsupportedSchema { .. } | MetaTagDecode::Malformed { .. } => {
            let raw = tags
                .get(&format!("tag:{KOPIUR_META_TAG}"))
                .or_else(|| tags.get(KOPIUR_META_TAG))
                .map(String::as_str)
                .unwrap_or_default();
            BTreeMap::from([(
                KOPIUR_META_TAG.to_string(),
                truncate_utf8(raw, META_TAG_WIRE_CAP_BYTES).to_string(),
            )])
        }
    }
}
