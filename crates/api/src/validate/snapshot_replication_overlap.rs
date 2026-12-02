//! The pure identity-overlap decision for `SnapshotReplication` admission
//! (issue #368).
//!
//! A replication copies SOURCE identities into the destination repository. When
//! a destination-side `SnapshotPolicy` writes **directly** into that same
//! repository under an identity the replication's `spec.selection` would also
//! select, replicated copies and the policy's own snapshots interleave in one
//! kopia identity's history — and with `pruning: mirrorSource` a source-side
//! deletion cascades into an identity the destination does not merely mirror
//! (the data-loss combination the webhook denies).
//!
//! This module is only the **decision**: the webhook lists the destination's
//! policies, resolves their identities, and calls
//! [`replication_identity_overlap`]. Matching semantics are byte-identical to
//! the replication mover's selection (`crates/mover/src/replicate/select.rs`): an
//! identity is selected when it matches at least one `include` matcher (an
//! empty `include` list means *everything*) and no `exclude` matcher — exclude
//! always wins — and a fully-empty matcher defensively matches NOTHING (the
//! webhook refuses one upstream, but an invalid matcher must never select or
//! exclude the world).

use crate::common::ResolvedIdentity;
use crate::identity_string;
use crate::snapshot_replication::{IdentityMatcher, component_glob_matches};

/// The destination-side identities (rendered as kopia's
/// `username@hostname[:path]`) that `include`/`exclude` would select — i.e.
/// identities this replication would copy INTO while a destination policy also
/// writes them directly. Empty means no overlap. Sorted and de-duplicated so
/// the admission message (and any test) is deterministic.
///
/// ```
/// use kopiur_api::common::ResolvedIdentity;
/// use kopiur_api::snapshot_replication::IdentityMatcher;
/// use kopiur_api::validate::replication_identity_overlap;
///
/// let dest = vec![ResolvedIdentity {
///     username: "pg".into(),
///     hostname: "billing".into(),
///     source_path: Some("/pvc/data".into()),
/// }];
/// // An absent selection (empty include) selects everything → overlap.
/// assert_eq!(
///     replication_identity_overlap(&[], &[], &dest),
///     vec!["pg@billing:/pvc/data".to_string()],
/// );
/// // Excluding the identity clears it.
/// let exclude = vec![IdentityMatcher { username: Some("pg".into()), ..Default::default() }];
/// assert!(replication_identity_overlap(&[], &exclude, &dest).is_empty());
/// ```
pub fn replication_identity_overlap(
    include: &[IdentityMatcher],
    exclude: &[IdentityMatcher],
    identities: &[ResolvedIdentity],
) -> Vec<String> {
    let mut out: Vec<String> = identities
        .iter()
        .filter(|id| {
            let included =
                include.is_empty() || include.iter().any(|m| overlap_matcher_matches(m, id));
            included && !exclude.iter().any(|m| overlap_matcher_matches(m, id))
        })
        .map(identity_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// One matcher against one resolved identity: every PRESENT component must
/// [`component_glob_matches`] its counterpart (an absent matcher component
/// matches anything); an all-absent matcher matches nothing (defensive — see
/// module doc). An identity with no `source_path` matches a `sourcePath`
/// pattern only when the pattern covers the empty string (`"*"` does).
fn overlap_matcher_matches(m: &IdentityMatcher, id: &ResolvedIdentity) -> bool {
    if m.username.is_none() && m.hostname.is_none() && m.source_path.is_none() {
        return false;
    }
    m.username
        .as_deref()
        .is_none_or(|p| component_glob_matches(p, &id.username))
        && m.hostname
            .as_deref()
            .is_none_or(|p| component_glob_matches(p, &id.hostname))
        && m.source_path
            .as_deref()
            .is_none_or(|p| component_glob_matches(p, id.source_path.as_deref().unwrap_or("")))
}

#[cfg(test)]
mod tests;
