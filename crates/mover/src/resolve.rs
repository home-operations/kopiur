//! Re-resolving a snapshot's CURRENT manifest id after kopia rewrites it.
//!
//! kopia assigns a **new** manifest id whenever a snapshot manifest is edited:
//! `snapshot pin`/`unpin` both call kopia's `UpdateSnapshot`, which *saves a new
//! manifest and deletes the old manifest id*. The id stored in
//! `Snapshot.status.snapshot.kopiaSnapshotID` at create time therefore goes
//! stale the moment the snapshot is pinned — pointing at a deleted manifest. A
//! restore/delete/`fromPolicy` keyed on the stale id then fails (`content … not
//! found`) or, worse, the finalizer delete silently no-ops and orphans the live
//! pinned manifest.
//!
//! A snapshot's *source path* and *start time* survive the manifest rewrite, so
//! we re-match on those. A path alone is NOT globally unique, though: the same
//! PVC subpath (e.g. `/pvc/data`) repeats across namespaces, and — in a shared
//! repository — across clusters, so a path-only match can select (and, in the
//! delete path, DELETE) a different identity's snapshot. When the caller has a
//! recorded `username`/`hostname` we require both to match too, in addition to
//! path; when it doesn't (anchors captured before identity was recorded), we
//! fall back to the previous path-only behavior exactly. This module is **pure
//! data** (no kopia subprocess, no kube) so the matching policy is
//! unit-testable on its own.

use chrono::{DateTime, Utc};
use kopiur_api::common::ResolvedIdentity;
use kopiur_kopia::{SnapshotListEntry, SnapshotSource};

/// The [`ResolvedIdentity`] kopia recorded a snapshot under (`user@host:path`),
/// copied verbatim from its listed/created [`SnapshotSource`].
///
/// The single home for this projection: the mover's create/restore/pin-restamp
/// status, replicated catalog copies, and the controller's discovered rows all
/// record the identity kopia reports, never one re-derived from the spec. A
/// `From` impl is impossible here (orphan rule: both types are foreign to the
/// mover).
pub fn resolved_identity_of(source: &SnapshotSource) -> ResolvedIdentity {
    ResolvedIdentity {
        username: source.user_name.clone(),
        hostname: source.host.clone(),
        source_path: Some(source.path.clone()),
    }
}

/// Whether `entry` is a candidate for `source_path`, optionally narrowed by
/// `identity` (`username`, `hostname`). `identity: None` matches on path
/// alone — the legacy behavior for anchors captured before identity was
/// recorded. Shared by [`match_current_manifest`] and the mover's
/// latest-snapshot pick (verify/restore-heal), which wants the single newest
/// candidate rather than an ambiguity-refusing unique match.
pub fn matches_source(
    entry: &SnapshotListEntry,
    source_path: &str,
    identity: Option<(&str, &str)>,
) -> bool {
    entry.source.path == source_path
        && match identity {
            Some((username, hostname)) => {
                entry.source.user_name == username && entry.source.host == hostname
            }
            None => true,
        }
}

/// Find the entry in `entries` corresponding to the snapshot identified by
/// `source_path` (+ `start_time` when known, + `identity` — `(username,
/// hostname)` — when known), after its manifest id may have changed. Returns
/// `None` when the match would be ambiguous — so a caller never re-stamps,
/// restores, or deletes the WRONG snapshot:
///
/// - `identity`, when `Some`, is applied together with the path: a candidate
///   must share the exact kopia `user_name`/`host`, not just the path — two
///   sources sharing a path (the same PVC subpath across namespaces, or,
///   in a shared repository, across clusters) must never cross-match.
///   `identity: None` (anchors captured before identity was recorded)
///   preserves the previous path-only behavior exactly.
/// - With a `start_time` anchor: the unique entry whose source path (+
///   identity) matches AND whose start time equals the anchor (compared as
///   instants, not strings, so `Z` vs `+00:00` formatting never matters).
/// - Without a `start_time` anchor: the single path(+identity) match, or
///   `None` if several snapshots share that combination (we cannot tell which
///   one is meant).
///
/// An empty `source_path` always yields `None` (nothing to anchor on).
pub fn match_current_manifest<'a>(
    entries: &'a [SnapshotListEntry],
    source_path: &str,
    start_time: Option<DateTime<Utc>>,
    identity: Option<(&str, &str)>,
) -> Option<&'a SnapshotListEntry> {
    if source_path.is_empty() {
        return None;
    }
    let candidates = entries
        .iter()
        .filter(|e| matches_source(e, source_path, identity));
    match start_time {
        Some(anchor) => unique(candidates.filter(|e| e.start_time == anchor)),
        // No disambiguator: only safe when exactly one snapshot has this
        // path(+identity).
        None => unique(candidates),
    }
}

/// The single element of `it`, or `None` if it is empty or has more than one.
fn unique<'a, I>(mut it: I) -> Option<&'a SnapshotListEntry>
where
    I: Iterator<Item = &'a SnapshotListEntry>,
{
    let first = it.next()?;
    if it.next().is_some() {
        None
    } else {
        Some(first)
    }
}

#[cfg(test)]
mod tests;
