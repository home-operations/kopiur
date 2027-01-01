//! The catalog scan, once for both repository kinds (WI-26; CTL-C-3).
//!
//! [`run_catalog_scan`] is the ONLY writer of `status.storageStats.snapshotCount`
//! for either kind (arbiter verdict CTL-C-1): the `StorageStats` contract is
//! "aggregate repository storage figures from the last catalog scan", so the
//! count is always paired with the `totalSizeBytes` from the same observation.

use kopiur_kopia::SnapshotListEntry;
use kube::ResourceExt;

use super::shared::RepoObject;
use crate::catalog;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// The `DiscoveredSnapshotUnplaced` Warning event body: names the offending
/// hostnames and both fixes — the pre-M4 fixes (create/allow the namespace, or set
/// a fallback) AND the shared-repo posture (cluster identity + `Ignore`) so a
/// repository intentionally shared across clusters points at the fix that's
/// actually expected there, not just the single-cluster remedies. Pure.
///
/// Only a `ClusterRepository` can produce unplaced hosts: a namespaced
/// `Repository` places every non-foreign entry in its own namespace
/// ([`catalog::decide_namespace_placement`]).
pub(crate) fn unplaced_warning_message(hosts: &[&str]) -> String {
    format!(
        "discovered snapshots not placed: identity hostname(s) [{}] match no namespace in \
         spec.allowedNamespaces. Fix: create or allow those namespaces, or set \
         spec.catalog.fallbackNamespace. If the repository is shared across clusters, set \
         identityDefaults.cluster and catalog.foreignSnapshots: Ignore",
        hosts.join(", ")
    )
}

/// The status body a completed scan writes. Pure.
///
/// `scan_token` is the live `catalog-scan-requested-at` annotation: ANY
/// completed scan (not just one the token itself triggered) honors it, since
/// the request was for "materialize the catalog", not "run a scan for this
/// specific reason". `scanRequestAttemptAt` is deliberately left as-is —
/// equality retirement (`token == honored`) makes it inert from here on
/// regardless of its value.
pub(crate) fn scan_status_patch(
    discovered: i64,
    foreign_total: i64,
    coverage: &serde_json::Value,
    total_snapshot_count: i64,
    size_bytes: i64,
    scan_token: Option<&str>,
    now: &str,
) -> serde_json::Value {
    let mut catalog_patch = serde_json::json!({
        "discoveredBackupCount": discovered,
        "lastRefreshAt": now,
        "foreignSnapshotCount": foreign_total,
        "coverage": coverage,
    });
    if let Some(token) = scan_token {
        catalog_patch["scanRequestHonored"] = serde_json::Value::String(token.to_string());
    }
    serde_json::json!({
        "catalog": catalog_patch,
        "storageStats": { "snapshotCount": total_snapshot_count, "totalSizeBytes": size_bytes },
    })
}

/// Run the shared catalog scan ([`crate::catalog::scan`]) for either repository
/// kind and reflect the outcome: the discovered-row count + `lastRefreshAt`
/// stamp on `status.catalog`, the repository-wide snapshot count on
/// `storageStats`, and the size gauge. A cluster-scoped repository places each
/// discovered snapshot in the namespace named by its identity hostname when
/// allowed, else `catalog.fallbackNamespace`; snapshots with neither are
/// surfaced via a Warning Event naming the fix (never silently dropped).
///
/// `listing` is the snapshot set to reconcile against: produced in-process for
/// the bare-path filesystem backend, or carried back from the bootstrap Job for
/// everything else. `total_snapshot_count` is the authoritative repository-wide
/// count (may exceed `listing.len()` when the Job capped the returned entries —
/// `coverage`, see [`catalog::coverage_for`]).
/// `foreign_prefilter_dropped` is the count the mover's foreign-suffix prefilter
/// already dropped before this scan ever saw `listing` (`0` for the in-process
/// path, or when the prefilter is not armed — see the bootstrap work spec).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_catalog_scan<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    name: &str,
    listing: &[SnapshotListEntry],
    total_snapshot_count: i64,
    coverage: &catalog::ListingCoverage,
    foreign_prefilter_dropped: i64,
    // Logical bytes over the FULL listing, from the mover (#476): the capped
    // `listing` would under-count sources outside the window. `None` for the
    // in-process path (its listing is already complete) or an older mover.
    logical_bytes: Option<i64>,
) -> Result<()> {
    let repo_uid = repo
        .uid()
        .ok_or_else(|| Error::Invariant(format!("{} has no uid", R::KIND_STR)))?;
    let owner_ref = io::owner_ref_for(repo, R::KIND_STR)?;
    let outcome = catalog::scan(
        ctx,
        repo.scan_owner(name),
        owner_ref,
        &repo_uid,
        repo.placement(),
        &repo.any().route()?,
        repo.any().identity_cluster(),
        repo.spec_catalog(),
        listing,
        coverage,
    )
    .await;
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            catalog::request_rescan_after_failed_scan(
                ctx,
                &repo.repository_ref(),
                repo.scan_requested_token(),
                repo.scan_requested_honored(),
            )
            .await;
            return Err(e);
        }
    };
    let foreign_total = outcome.foreign + foreign_prefilter_dropped;

    if !outcome.unplaced_hosts.is_empty() {
        let hosts: Vec<&str> = outcome.unplaced_hosts.iter().map(String::as_str).collect();
        let msg = unplaced_warning_message(&hosts);
        tracing::warn!(repo = %name, hosts = ?hosts, "discovered snapshots skipped: no placement namespace");
        io::publish_warning_event(ctx, repo, "DiscoveredSnapshotUnplaced", "CatalogScan", &msg)
            .await;
    }

    // Logical bytes under management is recorded directly from kopia's data, both as
    // the metric gauge and as `storageStats.totalSizeBytes` (the integer form of the
    // human `total_size`), which backup preflight reads as `repository.sizeBytes`.
    let size_bytes =
        logical_bytes.unwrap_or_else(|| super::logical_bytes_under_management(listing));
    ctx.metrics.set_repo_size_bytes(repo, size_bytes);

    let patch = scan_status_patch(
        outcome.discovered,
        foreign_total,
        &serde_json::to_value(&outcome.coverage).unwrap_or_default(),
        total_snapshot_count,
        size_bytes,
        repo.scan_requested_token(),
        &chrono::Utc::now().to_rfc3339(),
    );
    io::patch_status(&repo.api(&ctx.client), name, patch).await?;
    Ok(())
}
