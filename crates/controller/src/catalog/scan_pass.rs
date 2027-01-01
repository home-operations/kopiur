//! The catalog scan IO: run the planner over a bootstrap listing, apply its
//! creates/expiries, and summarize the pass.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use k8s_openapi::api::core::v1::Namespace;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::api::{Api, ListParams};

use kopiur_api::common::CatalogBounds;
use kopiur_api::repository::RepositoryRoute;
use kopiur_api::{Snapshot, validate};
use kopiur_kopia::SnapshotListEntry;

use crate::context::Context;
use crate::error::Result;

use super::coverage::{coverage_detail, warn_if_partial};
use super::expiry::expire_rows;
use super::materialize::{backfill_recorded_meta, create_discovered_rows};
use super::{
    CatalogRow, ListingCoverage, Placement, PlacementPass, ScanOwner, candidate_namespaces,
    plan_catalog, plan_placements, produced_ids_for, rescan_token_after_failed_scan, rows_for,
};

/// What a [`scan`] did, for the caller's status patch / metrics / events.
#[derive(Debug)]
pub struct ScanOutcome {
    /// How much of the repository this scan's listing spoke for (the
    /// `status.catalog.coverage` value, as of this scan).
    pub coverage: kopiur_api::repository::CatalogCoverage,
    /// Planned expiries whose delete failed (never 404s, which are done). A
    /// non-zero count makes [`scan`] return [`Error::CatalogExpiryIncomplete`](crate::error::Error::CatalogExpiryIncomplete)
    /// after every delete was attempted; carried here for the summary log.
    pub expire_failed: i64,
    /// Discovered rows created this scan.
    pub created: i64,
    /// Discovered rows expired (CR deleted; kopia snapshot untouched).
    pub expired: i64,
    /// Discovered rows of this repository after the scan (the
    /// `status.catalog.discoveredBackupCount` value).
    pub discovered: i64,
    /// `ClusterRepository` only: identity hostnames that mapped to no allowed
    /// namespace and had no `fallbackNamespace` — their snapshots got no row.
    /// The caller surfaces these (Event + log) with the fix.
    pub unplaced_hosts: BTreeSet<String>,
    /// Snapshots in this scan's listing classified as another cluster's (or a bare
    /// host treated the same way — see [`PlacementPass::foreign_count`]). The
    /// caller adds any count the mover's prefilter already dropped before this
    /// scan ever saw them (never double-counted: a mover-dropped entry never
    /// reaches this scan). The `status.catalog.foreignSnapshotCount` /
    /// `kopiur_repo_foreign_snapshots` value.
    pub foreign: i64,
    /// Entries whose `kopiur-meta` tag declared a schema newer than this
    /// operator understands (degraded to recorded-absent). Aggregated per scan,
    /// like the foreign-suffix counts — never a per-entry log line a foreign
    /// writer could amplify.
    pub meta_unsupported: i64,
    /// Entries whose `kopiur-meta` tag was present but undecodable (degraded to
    /// recorded-absent). Aggregated per scan, same rule as above.
    pub meta_malformed: i64,
    /// Discovered entries whose CR create/status write was rejected 4xx and was
    /// skipped so the rest of the scan proceeds (a single bad entry used to
    /// re-wedge every pass).
    pub create_failed: i64,
    /// Existing `Snapshot` CRs backfilled with `status.recorded`
    /// (+ description) this scan.
    pub backfilled: i64,
}

/// After a FAILED [`scan`]: stamp a fresh scan-request token on the repository
/// (unless one is already pending) so the scan is actually retried — see
/// [`rescan_token_after_failed_scan`] for why nothing else would. Best-effort:
/// a failed stamp is logged, never allowed to replace the scan's own error,
/// which the caller returns regardless.
pub async fn request_rescan_after_failed_scan(
    ctx: &Context,
    repo_ref: &kopiur_api::common::RepositoryRef,
    token: Option<&str>,
    honored: Option<&str>,
) {
    let Some(fresh) = rescan_token_after_failed_scan(token, honored, Utc::now()) else {
        return;
    };
    let default_ns = repo_ref.namespace.clone().unwrap_or_default();
    if let Err(e) =
        crate::io::request_catalog_scan(&ctx.client, repo_ref, &default_ns, &fresh).await
    {
        tracing::warn!(
            repo = %repo_ref.name,
            error = %e,
            "catalog scan failed and could not schedule a retry; it will re-run on the next \
             spec change, periodic refresh, or catalog-scan-requested-at annotation"
        );
    }
}

/// The rows whose recorded hosts the placement pass must classify. Under
/// `Complete` no out-of-window row is ever a keep candidate (absent from a
/// complete listing = gone), so classifying their hosts would only add Namespace
/// GETs — and new ways for the scan to fail — for no decision.
fn placement_rows<'r>(coverage: &ListingCoverage, rows: &'r [CatalogRow]) -> &'r [CatalogRow] {
    match coverage {
        ListingCoverage::Complete => &[],
        ListingCoverage::Capped { .. } | ListingCoverage::Partial { .. } => rows,
    }
}

/// Run a catalog scan: LIST the relevant `Snapshot` CRs, run the identity-aware
/// placement pass ([`plan_placements`]), [`plan_catalog`], then create/expire rows.
/// The caller supplies the kopia listing (in-process for bare-path filesystem, from
/// the bootstrap Job's result for everything else) and patches its own status from
/// the returned outcome.
///
/// `route` says whose name the repository's snapshots are recorded under.
///
/// `cluster` is the consuming repository's `identityDefaults.cluster` (`Repository`
/// or `ClusterRepository`; `None` when the repository has no cluster identity set).
#[allow(clippy::too_many_arguments)]
pub async fn scan(
    ctx: &Context,
    owner: ScanOwner<'_>,
    owner_ref: OwnerReference,
    repo_uid: &str,
    placement: Placement<'_>,
    route: &RepositoryRoute,
    cluster: Option<&str>,
    catalog: Option<&CatalogBounds>,
    listing: &[SnapshotListEntry],
    coverage: &ListingCoverage,
) -> Result<ScanOutcome> {
    let repo_name = match owner {
        ScanOwner::Repository { name, .. } | ScanOwner::ClusterRepository { name } => name,
    };
    // Before any IO, so a scan that then fails (a LIST/GET/create error) still
    // surfaces the Partial state it was asked to act on.
    warn_if_partial(repo_name, coverage);

    // One install-scope-wide LIST serves both sides of the plan: this repository's
    // discovered rows (by the dedup labels — always controller-stamped) AND the
    // produced snapshots whose ids must never be re-discovered. Cluster-wide in
    // cluster scope on purpose: a ClusterRepository's rows live in many
    // namespaces, and a SnapshotPolicy may reference a Repository across
    // namespaces. In namespaced scope the LIST is narrowed to the release
    // namespace — Role RBAC makes a cluster-wide LIST a permanent 403 (which
    // wedged every namespaced Repository at Initializing), and both cross-
    // namespace cases above are structurally out of a namespaced install's
    // world. No label selector: a bare `kubectl create` manual Snapshot may
    // carry no origin label, and missing it here would duplicate it as a
    // discovered row. The LIST is refresh-gated (default 1h), not per-reconcile.
    let all_api: Api<Snapshot> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let all_snapshots = all_api.list(&ListParams::default()).await?.items;
    let rows = rows_for(route, repo_uid, &all_snapshots);
    let produced_ids = produced_ids_for(owner, repo_uid, &all_snapshots);

    // Identity-aware placement pass over the FULL listing (plus the hostnames of
    // rows outside the listing window), BEFORE plan_catalog (see the module docs):
    // thin IO here (one cached `Namespace` GET per distinct candidate namespace,
    // only for the `Cluster` placement kind), then the pure decision in
    // `plan_placements`.
    let foreign = CatalogBounds::effective_foreign_snapshots(catalog);
    let mut ns_allowed: BTreeMap<String, bool> = BTreeMap::new();
    if let Placement::Cluster { allowed, .. } = &placement {
        let rows = placement_rows(coverage, &rows);
        for candidate in candidate_namespaces(route, listing, rows, cluster) {
            let ns_api: Api<Namespace> = Api::all(ctx.client.clone());
            let labels = ns_api
                .get_opt(&candidate)
                .await?
                .map(|n| n.metadata.labels.unwrap_or_default());
            let ok = labels.as_ref().is_some_and(|l| {
                validate::validate_consumer_against_cluster_repo(
                    &candidate,
                    repo_name,
                    allowed,
                    Some(l),
                )
                .is_ok()
            });
            ns_allowed.insert(candidate, ok);
        }
    }
    let pass = plan_placements(
        route,
        listing,
        placement_rows(coverage, &rows),
        cluster,
        foreign,
        &placement,
        &ns_allowed,
    );

    let retain = catalog.and_then(|c| c.retain.as_ref());
    let plan = plan_catalog(
        &rows,
        &produced_ids,
        &pass.foreign_ignored_ids,
        &pass.row_foreign_ignored_ids,
        listing,
        coverage,
        retain,
        Utc::now(),
    );

    let mut outcome = ScanOutcome {
        coverage: coverage.as_status(),
        expire_failed: 0,
        created: 0,
        expired: 0,
        discovered: 0,
        unplaced_hosts: BTreeSet::new(),
        foreign: pass.foreign_count,
        meta_unsupported: 0,
        meta_malformed: 0,
        create_failed: 0,
        backfilled: 0,
    };

    create_discovered_rows(
        ctx,
        route,
        &owner_ref,
        repo_name,
        repo_uid,
        &plan,
        &pass,
        &mut outcome,
    )
    .await?;
    let backfill_failed =
        backfill_recorded_meta(ctx, repo_name, listing, &all_snapshots, &mut outcome).await;

    let tally = expire_rows(ctx, &plan.expire).await;
    outcome.expired = tally.expired;
    outcome.expire_failed = tally.failed;

    outcome.discovered = (rows.len() as i64 - outcome.expired).max(0) + outcome.created;
    log_scan_summary(repo_name, &outcome, &pass, backfill_failed, coverage);
    // Only after every delete was attempted: a failure fails the scan so
    // `lastRefreshAt` is not stamped and the retry re-scans the remainder.
    tally.check(plan.expire.len() as i64)?;
    Ok(outcome)
}

/// The per-scan summary logging: one info line when the scan changed anything,
/// and ONE aggregated warn for decode/write degradations — counts only, never
/// per-entry lines (a foreign writer controls the tag values and must not be
/// able to make a scan emit thousands of warnings).
fn log_scan_summary(
    repo_name: &str,
    outcome: &ScanOutcome,
    pass: &PlacementPass,
    backfill_failed: i64,
    coverage: &ListingCoverage,
) {
    let changed = outcome.created > 0
        || outcome.expired > 0
        || outcome.expire_failed > 0
        || outcome.foreign > 0
        || outcome.backfilled > 0
        || outcome.create_failed > 0;
    if changed {
        // Bounded top-N (never in status: cardinality is foreign-writer-controlled).
        let mut top: Vec<(&String, &i64)> = pass.foreign_suffix_counts.iter().collect();
        top.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        top.truncate(5);
        tracing::info!(
            repo = repo_name,
            coverage = %coverage_detail(coverage),
            created = outcome.created,
            expired = outcome.expired,
            expire_failed = outcome.expire_failed,
            discovered = outcome.discovered,
            foreign = outcome.foreign,
            backfilled = outcome.backfilled,
            foreign_top_suffixes = ?top,
            "catalog scan reconciled discovered Snapshot CRs"
        );
    }
    if outcome.expire_failed > 0 {
        tracing::warn!(
            repo = repo_name,
            expired = outcome.expired,
            expire_failed = outcome.expire_failed,
            coverage = %coverage_detail(coverage),
            "catalog scan could not delete some stale discovered Snapshots; retrying. \
             If this persists, check the API server and that the operator can delete \
             snapshots.kopiur.home-operations.com"
        );
    }
    if outcome.meta_unsupported > 0 || outcome.meta_malformed > 0 || outcome.create_failed > 0 {
        tracing::warn!(
            repo = repo_name,
            meta_unsupported = outcome.meta_unsupported,
            meta_malformed = outcome.meta_malformed,
            create_failed = outcome.create_failed,
            backfill_failed,
            "catalog scan could not fully record some snapshots (unreadable kopiur-meta or \
             rejected by the API server); those rows have no status.recorded"
        );
    }
}
