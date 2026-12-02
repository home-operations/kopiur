//! `status.verificationStamps` keys: compose, parse and liveness-check the
//! `(repository, member)` stamp key.

use std::collections::BTreeSet;

/// **Pure.** The `status.verificationStamps` key one (repository, member) cell
/// stamps, or `None` for the classic flat `status.lastVerified` write.
///
/// `#` is the member separator because it cannot occur in a repo key
/// ([`kopiur_api::common::repo_key`] is `Kind/ns/name`), which makes
/// [`parse_stamp_key`] total and unambiguous. A member-only key (a single-repo
/// policy that fans out) is therefore `#<member_tag>` — an empty repo segment.
pub fn stamp_key(repo_key: Option<&str>, member_tag: Option<&str>) -> Option<String> {
    // The load-bearing invariant of the whole prune. If a repo key ever
    // admitted '#', `parse_stamp_key` would split it in the wrong place, the
    // repo segment would not match any current key, and `stamp_key_live` would
    // delete a LIVE stamp every reconcile — `lastVerified` would silently never
    // advance and a due deep verify would re-fire forever. Asserted over real
    // `repo_key` output in `tests::repo_keys_are_hash_free_so_the_separator_is_unambiguous`.
    debug_assert!(
        repo_key.is_none_or(|r| !r.contains('#')),
        "repository key {repo_key:?} contains the '#' member separator"
    );
    match (repo_key, member_tag) {
        (None, None) => None,
        (Some(r), None) => Some(r.to_string()),
        (r, Some(m)) => Some(format!("{}#{m}", r.unwrap_or(""))),
    }
}

/// **Pure and total.** Split a persisted stamp key into its
/// `(repository segment, member tag)`. A key with no `#` is repo-only (the
/// #368 shape); an empty repository segment is a single-repo fan-out.
pub fn parse_stamp_key(key: &str) -> (&str, Option<&str>) {
    match key.rsplit_once('#') {
        Some((repo, member)) => (repo, Some(member)),
        None => (key, None),
    }
}

/// **Pure.** Whether a persisted `verificationStamps` key still describes a
/// LIVE cell, i.e. must survive the prune.
///
/// `repo_keys` carries the empty string for a single-repo policy (the
/// repo-agnostic segment its keys use). `member_tags` is empty when the policy
/// does not fan out.
///
/// This replaces the #368 prune, which kept a key only when it equalled a
/// current repo key **exactly** — so it deleted every member-keyed stamp on the
/// very next reconcile (and, for a single-repo policy, nulled the whole map
/// every pass). With the stamps gone the fold could never advance
/// `lastVerified`, and a due deep verify re-fired every slot forever.
pub fn stamp_key_live(key: &str, repo_keys: &BTreeSet<&str>, member_tags: &BTreeSet<&str>) -> bool {
    let (repo, member) = parse_stamp_key(key);
    repo_keys.contains(repo)
        && match member {
            Some(m) => member_tags.contains(m),
            // A bare repo key is live only while there is no member dimension:
            // once the policy fans out, the pre-fan-out stamp described a
            // PATHLESS run that false-passed and must not anchor anything.
            None => member_tags.is_empty(),
        }
}
