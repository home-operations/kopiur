//! Discovered-snapshot catalog: materialize (and expire) `origin: discovered`
//! `Snapshot` CRs from a repository's kopia snapshot listing (ADR §2.1/§2.3,
//! §3.1 `catalog`).
//!
//! Shared by the `Repository` and `ClusterRepository` reconcilers so the rules
//! cannot fork between the two kinds. The catalog **decision** is a pure
//! function ([`plan_catalog`]) and is unit-tested exhaustively here; the kube
//! LIST/create/delete and the cross-namespace placement lookups are the thin IO
//! parts ([`scan`]).
//!
//! ## The rules (all enforced by [`plan_catalog`])
//!
//! - **Dedup** by `(repository CR UID, kopiaSnapshotID)`: two scans never
//!   materialize the same snapshot twice, and the same kopia snapshot under a
//!   *different* repository CR is a distinct row (that's how adopting a
//!   repository materializes snapshots another `Repository` produced).
//! - **Produced snapshots are not "discovered".** A snapshot whose id is already
//!   carried by a scheduled/manual `Snapshot` CR resolving to *this* repository
//!   never gets a discovered row — `discovered` means "found in the repository,
//!   not produced through this CR" (a rescan must not duplicate this cluster's
//!   own backups).
//! - **Bounds** (`spec.catalog.retain`): the most-recent `perIdentity` rows per
//!   `username@hostname:path`, nothing older than `maxAgeDays`. Rows beyond the
//!   bounds are **expired — the CR is deleted, the kopia snapshot is untouched**
//!   (discovered rows are forced `deletionPolicy: Retain`, §4.5). The bounds apply
//!   to EXISTING rows too, including rows outside the listing window (ranked by
//!   their own recorded identity and end time), so `retain` really does bound the
//!   etcd footprint on a large repository.
//! - **Absence expiry** (issue #476): a row whose snapshot was deleted
//!   repository-side (an external writer pruned it) is expired. The bootstrap
//!   mover caps the entries it returns (the *window*), so "absent from the window"
//!   alone proves nothing; [`ListingCoverage`] ([`coverage_for`]) says what the
//!   scan can prove:
//!   - `Complete` — the listing is every snapshot: absent means gone.
//!   - `Capped` — the window was capped, but the mover shipped a membership
//!     digest over the FULL listing: a row whose id the digest does not contain
//!     is gone and expires (the digest's error is one-sided — it can only keep a
//!     row, never wrongly expire one); a row it does contain is kept, subject to
//!     `retain`.
//!   - `Partial` — capped with no usable digest (an old mover, a repository past
//!     the digest's ceiling, or a digest that failed validation): absence is
//!     unknowable, so out-of-window rows are kept unless `retain`, produced, or
//!     foreign-ignored rules expire them.
//!
//!   Rows outside the window only ever take the `perIdentity` slots the window
//!   left free for their identity, so they never displace a row the window saw
//!   (an old mover's window is not newest-first).
//!
//! ## Identity-aware placement (multi-cluster shared repo)
//!
//! When a repository's `identityDefaults.cluster` is set (M1: [`kopiur_api::classify_hostname`]/
//! [`kopiur_api::HostClass`]), a scan runs ONE placement pass over the FULL listing
//! BEFORE [`plan_catalog`] ([`plan_placements`]): every distinct hostname is classified
//! `Bare`/`OwnCluster`/`ForeignCluster` and decided [`Place`](PlacementDecision::Place)/
//! [`Unplaced`](PlacementDecision::Unplaced)/[`ForeignIgnored`](PlacementDecision::ForeignIgnored)
//! ([`decide_cluster_placement`]/[`decide_namespace_placement`], pure). Entries decided
//! `ForeignIgnored` are fed to `plan_catalog` exactly like `produced_ids` — filtered in
//! the same `eligible` chain spot, so they never consume a `retain.perIdentity` slot,
//! and any PRE-EXISTING discovered row for one expires. The same pass also classifies
//! the recorded hostname of every row OUTSIDE the listing window
//! ([`PlacementPass::row_foreign_ignored_ids`], with its row-only candidate namespaces
//! included in the scan's cached `Namespace` GETs), so a foreign row the capped
//! window cannot see expires exactly as it would under a complete listing — whatever
//! the [`ListingCoverage`]. "Hostname" is always the policy's, read back from the recorded
//! identity ([`PlacementHost`]): through a kopia server login every snapshot may be
//! recorded under one hostname, and what does not read back is another user's, handled
//! like `ForeignCluster`. Without a cluster identity, every hostname
//! classifies `Bare` and this pass is byte-identical to the pre-M4 per-entry placement
//! (proven by fixture tests). `spec.catalog.foreignSnapshots` (M3:
//! [`ForeignSnapshots`](kopiur_api::common::ForeignSnapshots)/[`CatalogBounds::effective_foreign_snapshots`](kopiur_api::common::CatalogBounds::effective_foreign_snapshots)) decides what
//! happens to a `ForeignCluster`-classified entry: `Ignore` (default) drops it,
//! `Fallback` materializes it into `catalog.fallbackNamespace` like any other entry.
//! The mover's `BootstrapRepository` op additionally pre-filters `ForeignCluster`
//! entries BEFORE its own `MAX_RETURNED_SNAPSHOTS` cap when cluster mode is on and the
//! effective policy is `Ignore` (`catalog_foreign_prefilter_cluster`); this pass still
//! sees (and must still ignore) any **bare**-hostname foreign entries, which the mover
//! cannot pre-filter (classifying them needs a namespace lookup only the controller
//! can do).
//!
//! ## Refresh cadence
//!
//! An **initial** scan always runs — on first bootstrap and again on any spec
//! change (the `generation != observedGeneration` arm of [`scan_due`] /
//! [`bootstrap_recycle_due`]). **Repeated, timed** re-scans are **opt-in** via
//! `spec.catalog.periodicRefresh` (off by default): when enabled, a scan runs once
//! `status.catalog.lastRefreshAt` is older than the effective
//! `spec.catalog.refreshInterval` (default
//! [`kopiur_api::consts::DEFAULT_CATALOG_REFRESH_INTERVAL`]) — see [`refresh_due`].
//! With it off, a succeeded repository bootstraps once and is never recycled on a
//! timer. Gating the scan also gates the `lastRefreshAt` status write, so a Ready
//! repository's status is byte-stable between refreshes (the status-churn rule).
//! Object-store repositories re-list by recycling their finished bootstrap Job
//! ([`bootstrap_recycle_due`]); bare-path filesystem repositories re-list in-process.
//!
//! A third, **on-demand** mechanism (M4) sits alongside the two above: the policy
//! reconciler (M6) stamps `kopiur.home-operations.com/catalog-scan-requested-at`
//! (an opaque RFC3339 token) on the `Repository`/`ClusterRepository` when adopting
//! a delete-then-recreated repository, so its discovered snapshots materialize
//! immediately rather than waiting for a spec change or the periodic-refresh
//! timer. Retirement is by TOKEN EQUALITY against `status.catalog.scanRequestHonored`
//! (never a `lastRefreshAt` comparison, which would let an unrelated periodic/
//! generation scan silently "honor" a request it started before the request even
//! existed). The predicate is deliberately split in two, because a pending token
//! feeds two DIFFERENT decisions that must not share a rate limit:
//!
//! - [`scan_requested_pending`] — pure equality retirement, no rate limit. Used
//!   by [`scan_due`] to decide whether an ALREADY-COMPLETED bootstrap/listing
//!   should be materialized into the catalog now.
//! - [`scan_requested_due`] — [`scan_requested_pending`] plus a rate limit via
//!   `status.catalog.scanRequestAttemptAt`. Used by [`bootstrap_recycle_due`]/
//!   [`bootstrap_create_due`] to decide whether a NEW bootstrap Job may be
//!   LAUNCHED, so a pending token against an unreachable backend cannot recreate
//!   Jobs forever.
//!
//! Conflating the two (gating `scan_due` on the same rate-limited predicate that
//! gates the launch) wedges the request forever: `bootstrap_create_due` stamps
//! `scanRequestAttemptAt` the instant it launches a Job for a pending token, and
//! the finalize pass that scans that Job's result runs moments later — so it
//! would always see its own fresh stamp and refuse to scan, repeating
//! recycle→create→succeed→no-scan on every retry interval without ever honoring
//! the request.

mod cadence;
mod coverage;
mod expiry;
mod host;
mod materialize;
mod placement;
mod plan;
mod produced;
mod scan_pass;

pub use cadence::*;
pub use coverage::*;
pub use host::*;
pub use materialize::*;
pub use placement::*;
pub use plan::*;
pub use produced::*;
pub use scan_pass::*;

#[cfg(test)]
mod tests;
