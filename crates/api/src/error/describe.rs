//! Message helpers that render the bounded name lists embedded in some
//! [`ValidationError`](super::ValidationError) variants, shared verbatim with the
//! webhook's admission warnings.

/// Render the consumer list for [`ValidationError::RepositoryIdentityWouldFork`](super::ValidationError::RepositoryIdentityWouldFork):
/// the count, then up to [`CONSUMER_LIST_SHOWN`] `namespace/name`s, then
/// `"and N more"` for the rest. Also reused verbatim by the webhook to build the
/// admission WARNING when the same change is acknowledged, so the deny message
/// and the warning always name the same policies the same way.
///
/// ```
/// use kopiur_api::error::describe_identity_change_consumers;
///
/// assert_eq!(
///     describe_identity_change_consumers(&["billing/pg".to_string()]),
///     "1 SnapshotPolicy consumer(s) with existing snapshot history (billing/pg)",
/// );
/// let many: Vec<String> = (0..7).map(|i| format!("ns/pg-{i}")).collect();
/// let rendered = describe_identity_change_consumers(&many);
/// assert!(rendered.starts_with("7 SnapshotPolicy consumer(s)"));
/// assert!(rendered.ends_with("and 2 more)"), "{rendered}");
/// ```
pub fn describe_identity_change_consumers(consumers: &[String]) -> String {
    let total = consumers.len();
    let mut names = consumers
        .iter()
        .take(CONSUMER_LIST_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if total > CONSUMER_LIST_SHOWN {
        names.push_str(&format!(", and {} more", total - CONSUMER_LIST_SHOWN));
    }
    format!("{total} SnapshotPolicy consumer(s) with existing snapshot history ({names})")
}

/// How many consumer names [`describe_identity_change_consumers`] spells out
/// before collapsing the rest into `"and N more"`.
const CONSUMER_LIST_SHOWN: usize = 5;

/// Render the overlap list for
/// [`ValidationError::SnapshotReplicationOverlapMirrorSource`](super::ValidationError::SnapshotReplicationOverlapMirrorSource): the count, then
/// up to [`CONSUMER_LIST_SHOWN`] identities, then `"and N more"`. Also reused
/// verbatim by the webhook to build the non-blocking admission WARNING for the
/// same overlap without `mirrorSource`, so the deny message and the warning
/// always name the same identities the same way.
///
/// ```
/// use kopiur_api::error::describe_overlapping_identities;
///
/// assert_eq!(
///     describe_overlapping_identities(&["pg@billing:/pvc/data".to_string()]),
///     "1 destination-side SnapshotPolicy identity(ies) (pg@billing:/pvc/data)",
/// );
/// let many: Vec<String> = (0..7).map(|i| format!("pg-{i}@ns:/p")).collect();
/// let rendered = describe_overlapping_identities(&many);
/// assert!(rendered.starts_with("7 destination-side"));
/// assert!(rendered.ends_with("and 2 more)"), "{rendered}");
/// ```
pub fn describe_overlapping_identities(identities: &[String]) -> String {
    let total = identities.len();
    let mut names = identities
        .iter()
        .take(CONSUMER_LIST_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if total > CONSUMER_LIST_SHOWN {
        names.push_str(&format!(", and {} more", total - CONSUMER_LIST_SHOWN));
    }
    format!("{total} destination-side SnapshotPolicy identity(ies) ({names})")
}
