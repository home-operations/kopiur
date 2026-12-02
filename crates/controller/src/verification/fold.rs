//! **Pure.** Fold per-cell verification stamps into the policy-level
//! `status.lastVerified` summary.

use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

use super::stamp_key;

/// The controller-side fold of per-repo verification state (#368): the
/// authoritative `status.verification` Vec + flat `lastVerified`, derived from
/// the CURRENT repository set, the previous Vec, and the movers' entry-keyed
/// `verificationStamps`.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldedVerification {
    /// One entry per CURRENT repository, in spec order — entries for
    /// repositories no longer in the spec are PRUNED (audit m10: a stale entry
    /// would pin the flat MIN forever).
    pub entries: Vec<kopiur_api::snapshot_policy::RepoVerification>,
    /// The flat `status.lastVerified` for the multi-repo shape: the MINIMUM
    /// across the current repositories' timestamps — "everything is verified
    /// as of T" — and `None` until EVERY current repository has verified at
    /// least once (a partially-verified fleet must not display a reassuring
    /// timestamp).
    pub flat: Option<String>,
}

/// **Pure.** Fold the movers' entry-keyed stamps into the per-repo Vec the
/// controller owns (single writer: movers only ever merge-patch their own
/// `verificationStamps[<key>]` — a map key merge that cannot clobber a sibling
/// — and this fold is the only writer of `verification` itself).
///
/// Design note (the race the plan demands a decision on): SSA with per-entry
/// managers was rejected because `verification` is keyed by the `repository`
/// SUB-OBJECT, which cannot be an `x-kubernetes-list-map-keys` key (map keys
/// must be scalars), so per-entry SSA merging would have forced a redundant
/// scalar key field into the user-facing API. The stamp map gets the same
/// clobber-freedom from plain RFC 7396 map-key merging with no API distortion;
/// the race test lives in `kopiur-mover`'s
/// `concurrent_per_repo_stamps_both_survive_merge_patching` (write side) and
/// [`tests::fold_folds_both_concurrent_stamps`] (read side).
///
/// Per-repo timestamps are monotonic: an entry's `lastVerified` only advances
/// (`max` of the prior entry and the stamp), so re-reading a stale stamp is
/// idempotent and stamps never need deleting on consumption — only a repo's
/// REMOVAL from the spec prunes its entry (and its stamp key, by the caller
/// writing the pruned map back).
pub fn fold_verification(
    current: &[(kopiur_api::common::RepositoryRef, String)],
    existing: &[kopiur_api::snapshot_policy::RepoVerification],
    stamps: &BTreeMap<String, String>,
    members: &[String],
    ns: &str,
) -> FoldedVerification {
    use kopiur_api::snapshot_policy::RepoVerification;
    let entries: Vec<RepoVerification> = current
        .iter()
        .map(|(rref, key)| RepoVerification {
            repository: rref.clone(),
            last_verified: repo_cell_min(existing, stamps, members, key, ns),
        })
        .collect();
    let flat = entries
        .iter()
        .map(|e| e.last_verified.as_deref())
        .collect::<Option<Vec<_>>>()
        .and_then(|all| all.into_iter().min_by_key(|ts| rfc3339_or_min(ts)))
        .map(str::to_string);
    FoldedVerification { entries, flat }
}

/// **Pure.** One repository's folded `lastVerified`: the MIN over its member
/// cells (#456), or its single repo-keyed stamp when the policy does not fan
/// out.
///
/// The no-member arm keeps the #368 monotonic `max(prior entry, stamp)` so a
/// re-read stale stamp is idempotent. The member arm deliberately does NOT
/// carry the prior entry forward: a repository whose member set GREW is
/// genuinely no longer fully verified, and pinning the old (higher) value would
/// make a partially-verified repository look complete — the exact class of lie
/// #456 was.
fn repo_cell_min(
    existing: &[kopiur_api::snapshot_policy::RepoVerification],
    stamps: &BTreeMap<String, String>,
    members: &[String],
    key: &str,
    ns: &str,
) -> Option<String> {
    if members.is_empty() {
        let prior = existing
            .iter()
            .find(|e| kopiur_api::common::repo_key(&e.repository, ns) == key)
            .and_then(|e| e.last_verified.as_deref());
        return later_rfc3339(prior, stamps.get(key).map(String::as_str));
    }
    members
        .iter()
        .map(|m| {
            stamp_key(Some(key), Some(m))
                .and_then(|k| stamps.get(&k))
                .map(String::as_str)
        })
        .collect::<Option<Vec<_>>>()
        .and_then(|all| all.into_iter().min_by_key(|ts| rfc3339_or_min(ts)))
        .map(str::to_string)
}

/// **Pure.** The later of two RFC3339 timestamps (an unparseable side loses to
/// a parseable one; both unparseable/absent → `None`).
fn later_rfc3339(a: Option<&str>, b: Option<&str>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => {
            if rfc3339_or_min(a) >= rfc3339_or_min(b) {
                Some(a.to_string())
            } else {
                Some(b.to_string())
            }
        }
        (Some(one), None) | (None, Some(one)) => Some(one.to_string()),
        (None, None) => None,
    }
}

/// RFC3339 → `DateTime<Utc>`, with an unparseable value sorting first (so it
/// never wins a `max` and never anchors a `min` reassuringly late).
fn rfc3339_or_min(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}
