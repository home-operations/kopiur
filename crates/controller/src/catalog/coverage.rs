//! How much of the repository one scan's listing speaks for ([`ListingCoverage`]),
//! the membership-digest check behind it, and its operator-facing log lines.

use kopiur_api::repository::CatalogVisibility;
use kopiur_mover::bootstrap::BootstrapResult;
use kopiur_mover::digest::DecodedDigest;

/// How much of the repository one catalog scan's listing speaks for (issue #476).
///
/// The bootstrap mover caps the entries it ships back (the materialization
/// *window*), so a row whose snapshot is missing from the window may be either
/// deleted repository-side or merely out of the window. This says which of the
/// two the planner can tell apart; [`plan_catalog`](super::plan_catalog) matches it exhaustively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingCoverage {
    /// The listing holds every snapshot: absent from it means gone.
    Complete,
    /// The window was capped, but `present` is a membership set over every
    /// listed id: `!present.contains(id)` proves the snapshot is gone (a `true`
    /// may rarely be a false positive, which only keeps a row one scan longer).
    Capped {
        /// Membership over the full post-prefilter listing.
        present: DecodedDigest,
    },
    /// The window was capped and membership is unknown: a row absent from the
    /// window may still exist, so absence expiry is off (retain still bounds it).
    Partial {
        /// Why membership is unknown — surfaced in the scan's coverage log.
        reason: PartialReason,
    },
}

/// Why a truncated listing's membership is unknown ([`ListingCoverage::Partial`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartialReason {
    /// The mover predates the membership digest (fix: upgrade the mover image).
    MoverTooOld,
    /// The repository holds more snapshots than the digest can carry
    /// (fix: tighten `catalog.retain` or prune the repository).
    OverDigestBudget,
    /// The digest was present but failed validation; carries why.
    Invalid(String),
    /// A kopia server lists only what the login may see, and does not say that it left
    /// something out. The normal state of such a repository, not a fault.
    AclScoped,
}

impl ListingCoverage {
    /// The `status.catalog.coverage` value for this coverage.
    pub fn as_status(&self) -> kopiur_api::repository::CatalogCoverage {
        use kopiur_api::repository::CatalogCoverage;
        match self {
            ListingCoverage::Complete => CatalogCoverage::Complete,
            ListingCoverage::Capped { .. } => CatalogCoverage::Capped,
            ListingCoverage::Partial { .. } => CatalogCoverage::Partial,
        }
    }
}

/// What a bootstrap Job's catalog listing speaks for. Pure.
///
/// - The repository does not show everything → [`PartialReason::AclScoped`], whatever the
///   listing holds: a row may be missing because it is hidden.
/// - Not truncated → [`ListingCoverage::Complete`].
/// - Truncated with no digest → [`ListingCoverage::Partial`]: a current mover
///   always ships the digest unless the listing exceeded its budget, and old
///   movers never set `logicalBytes` either, so `logicalBytes` present means
///   [`PartialReason::OverDigestBudget`], absent means [`PartialReason::MoverTooOld`].
/// - Truncated with a digest → [`ListingCoverage::Capped`] only when it decodes
///   AND agrees with the rest of the result: its id count equals the listing's
///   (`snapshotCount - foreignSuffixDropped`) and it contains every returned
///   entry. Anything else is [`PartialReason::Invalid`] — a digest that is wrong
///   could answer "absent" for a present snapshot, the one unsafe direction.
pub fn coverage_for(visibility: CatalogVisibility, result: &BootstrapResult) -> ListingCoverage {
    match visibility {
        CatalogVisibility::Full => {}
        CatalogVisibility::AclScoped => {
            return ListingCoverage::Partial {
                reason: PartialReason::AclScoped,
            };
        }
    }
    if !result.snapshots_truncated {
        return ListingCoverage::Complete;
    }
    let Some(listed) = result.listed_ids.as_ref() else {
        let reason = match result.logical_bytes {
            Some(_) => PartialReason::OverDigestBudget,
            None => PartialReason::MoverTooOld,
        };
        return ListingCoverage::Partial { reason };
    };
    match verified_digest(listed, result) {
        Ok(present) => ListingCoverage::Capped { present },
        Err(why) => ListingCoverage::Partial {
            reason: PartialReason::Invalid(why),
        },
    }
}

/// Decode `listed` and cross-check it against the rest of `result`
/// ([`coverage_for`]). The error is the human-readable reason.
fn verified_digest(
    listed: &kopiur_mover::digest::ListedIds,
    result: &BootstrapResult,
) -> std::result::Result<DecodedDigest, String> {
    let decoded = listed.decode().map_err(|e| e.to_string())?;
    let expected = result.snapshot_count.unwrap_or(-1) - result.foreign_suffix_dropped;
    let held = i64::try_from(decoded.len()).unwrap_or(i64::MAX);
    if held != expected {
        return Err(format!(
            "digest holds {held} ids but the listing reported {expected} \
             (snapshotCount {:?} - foreignSuffixDropped {})",
            result.snapshot_count, result.foreign_suffix_dropped
        ));
    }
    if let Some(missing) = result.snapshots.iter().find(|e| !decoded.contains(&e.id)) {
        return Err(format!(
            "digest does not contain returned snapshot {}",
            missing.id
        ));
    }
    Ok(decoded)
}

/// The coverage as a log value: the variant, plus why when membership was
/// unknown (a digest can be large, so `Capped` never prints it).
pub(super) fn coverage_detail(coverage: &ListingCoverage) -> String {
    match coverage {
        ListingCoverage::Complete => "Complete".to_string(),
        ListingCoverage::Capped { present } => format!("Capped ({} ids)", present.len()),
        ListingCoverage::Partial { reason } => format!("Partial ({reason:?})"),
    }
}

/// The operator-facing fix for a [`ListingCoverage::Partial`] scan. Pure;
/// exhaustive so a new reason cannot ship without its remedy.
pub(super) fn partial_remedy(reason: &PartialReason) -> String {
    match reason {
        PartialReason::MoverTooOld => {
            "the mover image is older than the controller; set Helm `mover.image` to \
             the matching version"
                .to_string()
        }
        PartialReason::OverDigestBudget => {
            "the repository has too many snapshots to track (~86k); limit discovered \
             Snapshots with `spec.catalog.retain` (`perIdentity` / `maxAgeDays`)"
                .to_string()
        }
        PartialReason::Invalid(why) => format!(
            "the mover's snapshot list was invalid ({why}), so nothing was removed; the next \
             scan retries. If this repeats, report it as a kopiur bug"
        ),
        PartialReason::AclScoped => {
            "none needed: a kopia server does not say what it hides from this login".to_string()
        }
    }
}

/// ONE warning per `Partial` scan (issue #476): the state that used to leak
/// discovered rows silently. `Complete`/`Capped` are healthy and say nothing
/// here (the summary line carries the coverage).
pub(super) fn warn_if_partial(repo_name: &str, coverage: &ListingCoverage) {
    match coverage {
        ListingCoverage::Complete
        | ListingCoverage::Capped { .. }
        | ListingCoverage::Partial {
            reason: PartialReason::AclScoped,
        } => {}
        ListingCoverage::Partial {
            reason:
                reason @ (PartialReason::MoverTooOld
                | PartialReason::OverDigestBudget
                | PartialReason::Invalid(_)),
        } => tracing::warn!(
            repo = repo_name,
            coverage = %coverage_detail(coverage),
            fix = %partial_remedy(reason),
            "catalog coverage is Partial: discovered Snapshots whose kopia snapshots were \
             deleted will not be removed this scan (spec.catalog.retain still applies)"
        ),
    }
}
