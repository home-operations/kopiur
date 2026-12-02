//! The post-maintenance index-blob recount (#458), read off the `Maintenance`
//! CRs covering a repository.

use super::*;

/// The freshest post-maintenance index-blob recount among every `Maintenance`
/// covering repository `(kind, name)`, as `(count, observedAt)`.
///
/// Pure over an iterator of `Maintenance` so it is unit-tested without a
/// cluster. Unlike [`classify_maintenance`] it does not care whether the
/// covering `Maintenance` is operator-managed or hand-authored: both run real
/// maintenance against the same repository, so either one's recount is a valid
/// observation of it. With several covering CRs the newest `observedAt` wins,
/// ranked on the PARSED instant — never on the raw RFC3339 string.
///
/// The string order is chronological only for ONE spelling of the offset. The
/// mover writes `DateTime<Utc>::to_rfc3339()` (a literal `+00:00`), but a
/// hand-authored `Maintenance` — or a `kubectl patch` — may carry `Z` or any
/// other offset, and `Z` (0x5a) sorts ABOVE every digit. `…T00:00:00Z` would
/// then outrank the strictly later `…T00:00:01+00:00`, so a STALE
/// pre-compaction count could beat the fresh post-maintenance recount and
/// `IndexBlobHealth` would quote exactly the number #458 exists to stop
/// quoting. Parsing already happens (below) to reject unplaceable stamps; this
/// keeps the result instead of throwing it away.
///
/// An observation whose `observedAt` does not PARSE as RFC3339 is discarded
/// here rather than ranked. That is not defensive decoration: a hand-authored
/// or server-side-defaulted EMPTY [`ObservedIndexBlobs`] sub-object decodes to
/// `count: 0` with an empty stamp, and a zero count is the one value that must
/// never reach the fold — on a repository with no count of its own it would be
/// adopted outright and published as "0 index blobs", i.e. a perfectly healthy
/// index, silently clearing a real `IndexBlobHealth` warning. A stamp we cannot
/// place in time is not an observation.
pub fn newest_observed_index_blobs(
    items: impl IntoIterator<Item = Maintenance>,
    kind: RepositoryKind,
    name: &str,
    match_namespace: Option<&str>,
) -> Option<(i64, String)> {
    items
        .into_iter()
        .filter(|m| {
            let owner_ns = m.metadata.namespace.as_deref().unwrap_or_default();
            m.spec
                .repository
                .resolves_to(owner_ns, kind, name, match_namespace)
        })
        .filter_map(|m| {
            let observed = m.status?.observed_index_blobs?;
            let at = kopiur_api::common::parse_rfc3339_utc(&observed.observed_at)?;
            Some((at, observed.count, observed.observed_at))
        })
        .max_by_key(|(at, _, _)| *at)
        .map(|(_, count, observed_at)| (count, observed_at))
}

/// [`newest_observed_index_blobs`] against the shared `Maintenance` informer
/// store — the repository reconcilers' entry point. No new watch is needed:
/// both repository controllers already `.watches(Api::<Maintenance>)`, so the
/// mover's status patch wakes the reconcile that reads this.
///
/// Returns `None` — meaning "no recount, leave the repository's own count
/// standing" — in two distinct situations that must both be no-ops rather than
/// zeroes:
///
/// * the store has not synced yet (the same cold-cache degradation
///   [`maintenance_covered_by_foreign`] makes);
/// * the covering `Maintenance` is not in the store at all. Under a **namespaced**
///   install the informer is namespace-scoped, while a `ClusterRepository`'s
///   `Maintenance` lives wherever `spec.maintenance.namespace` puts it — so a
///   foreign maintenance namespace is genuinely invisible here. Treating that as
///   "zero index blobs" would silently clear a real `IndexBlobHealth` warning,
///   which is the opposite of what #458 asks for.
pub fn observed_index_blobs(
    ctx: &Context,
    kind: RepositoryKind,
    name: &str,
    match_namespace: Option<&str>,
) -> Option<(i64, String)> {
    if !ctx.maintenance_synced.load(Ordering::Relaxed) {
        return None;
    }
    newest_observed_index_blobs(
        ctx.maintenance_store.state().iter().map(|m| (**m).clone()),
        kind,
        name,
        match_namespace,
    )
}
