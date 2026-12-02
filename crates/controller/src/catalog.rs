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
//! the [`ListingCoverage`]. Without a cluster identity, every hostname
//! classifies `Bare` and this pass is byte-identical to the pre-M4 per-entry placement
//! (proven by fixture tests). `spec.catalog.foreignSnapshots` (M3:
//! [`ForeignSnapshots`]/[`CatalogBounds::effective_foreign_snapshots`]) decides what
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

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::Namespace;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::ResourceExt;
use kube::api::{Api, DeleteParams, ListParams};

use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::{CatalogBounds, CatalogRetain, ForeignSnapshots, RepositoryKind};
use kopiur_api::snapshot::repository_ref_for;
use kopiur_api::{HostClass, Snapshot, classify_hostname, validate};
use kopiur_kopia::{SnapshotListEntry, SnapshotSource};
use kopiur_mover::bootstrap::BootstrapResult;
use kopiur_mover::digest::DecodedDigest;

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// The dedup key for a discovered snapshot: `(Repository CR UID, kopiaSnapshotID)`
/// (ADR §2.1).
pub fn catalog_dedup_key(repo_uid: &str, snapshot_id: &str) -> (String, String) {
    (repo_uid.to_string(), snapshot_id.to_string())
}

/// The kopia identity a snapshot was taken under, as the canonical
/// `username@hostname:path` string `catalog.retain.perIdentity` groups by.
pub fn identity_key(source: &SnapshotSource) -> String {
    identity_key_parts(&source.user_name, &source.host, &source.path)
}

/// The one formatter behind [`identity_key`] AND a materialized row's identity
/// ([`rows_for`]), so a listing entry and the row it produced can never key into
/// different `perIdentity` buckets.
pub fn identity_key_parts(user: &str, host: &str, path: &str) -> String {
    format!("{user}@{host}:{path}")
}

/// How much of the repository one catalog scan's listing speaks for (issue #476).
///
/// The bootstrap mover caps the entries it ships back (the materialization
/// *window*), so a row whose snapshot is missing from the window may be either
/// deleted repository-side or merely out of the window. This says which of the
/// two the planner can tell apart; [`plan_catalog`] matches it exhaustively.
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
pub fn coverage_for(result: &BootstrapResult) -> ListingCoverage {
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

/// `true` when a catalog scan is due: never scanned, an unparseable stamp
/// (defensive — we wrote it), or `last_refresh_at + interval <= now`.
pub fn refresh_due(
    last_refresh_at: Option<&str>,
    interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    let Some(raw) = last_refresh_at else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(raw) else {
        return true;
    };
    let Ok(interval) = chrono::Duration::from_std(interval) else {
        return true;
    };
    last.with_timezone(&Utc) + interval <= now
}

/// Whether a fresh reverify request should force a re-probe now, bypassing the
/// refresh timer. Gated on the repo being `Ready` and the token differing from the
/// last one honored (`status.lastReverifyAt`) — that comparison is the loop guard.
pub fn reverify_due(token: Option<&str>, honored: Option<&str>, phase_ready: bool) -> bool {
    phase_ready && token.is_some() && token != honored
}

/// Whether a `catalog-scan-requested-at` token is still PENDING: present,
/// non-empty, and not yet retired by TOKEN EQUALITY against `honored`
/// (`status.catalog.scanRequestHonored`). Pure equality retirement — NO rate
/// limit.
///
/// This is the predicate [`scan_due`]'s token arm uses (deliberately NOT
/// [`scan_requested_due`]): `scan_due` decides whether an ALREADY-COMPLETED
/// bootstrap/listing gets materialized into the catalog, and that decision
/// must never be gated on the launch-side attempt stamp. [`bootstrap_recycle_due`]/
/// [`bootstrap_create_due`] write `scanRequestAttemptAt` the moment they launch a
/// Job for a pending token; if `scan_due`'s finalize-time check reused that same
/// rate-limited predicate, it would see its OWN just-written, still-fresh stamp
/// and refuse to scan — wedging the request forever behind a
/// recycle→create→succeed→no-scan loop that repeats every retry interval without
/// ever honoring it. Retirement still happens exactly once: [`scan`] writes
/// `scanRequestHonored` in the SAME pass that scans, so the next reconcile's
/// `token != honored` check is immediately false.
pub fn scan_requested_pending(token: Option<&str>, honored: Option<&str>) -> bool {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return false;
    };
    Some(token) != honored
}

/// The scan-request token to stamp after a catalog scan FAILED, or `None` when
/// one is already pending (#476 review).
///
/// A scan runs after the reconcile has already written `observedGeneration`, so a
/// failed scan (e.g. `CatalogExpiryIncomplete` mid-reclaim, or a LIST error)
/// would otherwise never be retried: [`scan_due`]'s generation arm is spent, and
/// with `periodicRefresh` off (the default) nothing else fires until the next spec
/// edit. Stamping a fresh `catalog-scan-requested-at` token reuses the on-demand
/// path — [`scan_requested_pending`] re-arms `scan_due`, and on the Job path
/// [`scan_requested_due`] relaunches the bootstrap under its existing rate limit —
/// and the next successful scan retires it via `scanRequestHonored` as usual. A
/// still-pending token already does all of that, so it is left untouched. Pure.
pub fn rescan_token_after_failed_scan(
    token: Option<&str>,
    honored: Option<&str>,
    now: DateTime<Utc>,
) -> Option<String> {
    (!scan_requested_pending(token, honored)).then(|| now.to_rfc3339())
}

/// Whether a pending scan-request token should be allowed to LAUNCH a new
/// bootstrap/scan attempt NOW — [`scan_requested_pending`] plus a rate limit on
/// top. Used only by [`bootstrap_recycle_due`]/[`bootstrap_create_due`] (which
/// decide whether to recreate a bootstrap Job against a possibly-unreachable
/// backend); [`scan_due`] uses the un-rate-limited [`scan_requested_pending`]
/// instead — see its doc for why conflating the two wedges the token forever.
///
/// True iff [`scan_requested_pending`] AND the rate limit allows a launch now:
/// `attempt_at` is `None`, OR `attempt_at` sorts lexicographically before
/// `token` (a NEWER token than the last attempt re-arms immediately — RFC3339
/// timestamps sort chronologically), OR the previous attempt for THIS token is
/// stale (`now - parse(attempt_at) >= retry_interval`: one retry per interval).
/// An unparseable `attempt_at` is treated as absent (fail open — this code is
/// the only writer of that field, so a parse failure means "never attempted",
/// not "malformed forever").
pub fn scan_requested_due(
    token: Option<&str>,
    honored: Option<&str>,
    attempt_at: Option<&str>,
    retry_interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    if !scan_requested_pending(token, honored) {
        return false;
    }
    // `scan_requested_pending` returning `true` guarantees `token` is `Some`
    // and non-empty.
    let token = token.unwrap_or_default();
    let Some(attempt_at) = attempt_at else {
        return true;
    };
    if attempt_at < token {
        return true;
    }
    let Ok(attempt) = DateTime::parse_from_rfc3339(attempt_at) else {
        return true;
    };
    let Ok(interval) = chrono::Duration::from_std(retry_interval) else {
        return true;
    };
    attempt.with_timezone(&Utc) + interval <= now
}

/// Whether a `Snapshot` should (re)write the reverify-request annotation. Rate
/// limited via the existing timestamp (shared across `Snapshot`s) so a wave of
/// failures forces at most one re-probe per `min_interval`. Absent/unparseable ⇒ yes.
pub fn should_request_reverify(
    existing: Option<&str>,
    now: DateTime<Utc>,
    min_interval: std::time::Duration,
) -> bool {
    let Some(raw) = existing else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(raw) else {
        return true;
    };
    let Ok(min_interval) = chrono::Duration::from_std(min_interval) else {
        return true;
    };
    last.with_timezone(&Utc) + min_interval <= now
}

/// The steady-state requeue for a Ready repository: the usual 5 minutes, or — only
/// when `periodicRefresh` is on — the catalog refresh interval when the user asked
/// for a faster re-scan cadence (otherwise a sub-5m `refreshInterval` would silently
/// never fire on time). With periodic refresh off, the interval is inert, so we stay
/// at the 5-minute liveness cadence.
pub fn reconcile_interval(catalog: Option<&CatalogBounds>) -> std::time::Duration {
    let base = std::time::Duration::from_secs(300);
    if CatalogBounds::periodic_refresh_enabled(catalog) {
        base.min(CatalogBounds::effective_refresh_interval(catalog))
    } else {
        base
    }
}

/// `true` when a *finished* bootstrap Job should be deleted so the next
/// reconcile re-runs it with a fresh `snapshot list`: the repository is `Ready`
/// and either the catalog refresh is due or the spec changed since the result
/// was taken (`generation != observedGeneration` — a re-pointed backend must
/// re-bootstrap, not keep reporting the old repository's identity).
#[allow(clippy::too_many_arguments)]
pub fn bootstrap_recycle_due(
    phase_is_ready: bool,
    generation: Option<i64>,
    observed_generation: Option<i64>,
    last_refresh_at: Option<&str>,
    job_completed_at: Option<&str>,
    interval: std::time::Duration,
    periodic_enabled: bool,
    scan_requested_token: Option<&str>,
    scan_requested_honored: Option<&str>,
    scan_requested_attempt_at: Option<&str>,
    scan_requested_retry_interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    if !phase_is_ready {
        return false;
    }
    if generation != observed_generation {
        return true;
    }
    // The timed refresh arm only fires when periodic refresh is opted in; otherwise a
    // succeeded bootstrap is never recycled on a timer (one-time bootstrap semantics).
    //
    // It additionally requires the finished Job's result to have been CONSUMED
    // already (`lastRefreshAt` >= the Job's `completionTime`): `lastRefreshAt`
    // is only stamped by finalize's scan, so recycling on the bare timer ate
    // any result whose Job round trip exceeded `refreshInterval` — the fresh
    // result arrived already-stale-by-the-timer, was recycled before finalize
    // could scan it, and the stamp never advanced: a load-dependent livelock
    // (Jobs churn forever, discovered rows never materialize) that only showed
    // on slow CI runners. Same launch-stamp/finalize-stamp discipline as the
    // scan-request token's `scanRequestAttemptAt`.
    //
    // The token arm uses the RATE-LIMITED `scan_requested_due` (not
    // `scan_requested_pending`): this predicate decides whether to recycle a
    // finished Job so a NEW one gets launched, and a pending token against an
    // unreachable backend must not do that on every reconcile — see
    // `scan_requested_pending`'s doc for the full rationale of the split. Fires
    // regardless of `periodic_enabled` — an on-demand request must not depend on
    // an opt-in feature the user may not have set.
    //
    // The token arm ALSO requires the finished result to have been consumed
    // (#297): adoption stamps a fresh token per wave, and on a busy repository
    // (thousands of candidates, several policies racing) a newer token is
    // routinely pending by the time the Job completes. Without this guard the
    // finished Job was deleted BEFORE finalize could scan its result — the work
    // was discarded, `scanRequestHonored` never caught up to the annotation,
    // and the Job recycled every ~15-25s for as long as adoption stayed hot.
    // Consume-then-recycle: finalize scans the result (and retires the token it
    // saw); a still-newer token then recycles on the NEXT pass, so every Job's
    // listing counts and each token still gets its fresh scan.
    (periodic_enabled
        && refresh_due(last_refresh_at, interval, now)
        && result_already_consumed(last_refresh_at, job_completed_at))
        || (scan_requested_due(
            scan_requested_token,
            scan_requested_honored,
            scan_requested_attempt_at,
            scan_requested_retry_interval,
            now,
        ) && result_already_consumed(last_refresh_at, job_completed_at))
}

/// Whether a finished bootstrap Job's result has already been scanned into the
/// catalog: `last_refresh_at` (stamped by finalize's scan) is at or after the
/// Job's `completionTime`. `last_refresh_at: None` with a finished Job means
/// the result IS the first scan's input — not consumed. Missing/unparseable
/// completion info fails open to "consumed" (the pre-fix timer behavior):
/// this fn is a recycle GUARD, and failing open only re-permits the old
/// recycle, never blocks finalize.
fn result_already_consumed(last_refresh_at: Option<&str>, job_completed_at: Option<&str>) -> bool {
    let Some(completed) = job_completed_at else {
        return true;
    };
    let Ok(completed) = DateTime::parse_from_rfc3339(completed) else {
        return true;
    };
    let Some(refreshed) = last_refresh_at else {
        return false;
    };
    match DateTime::parse_from_rfc3339(refreshed) {
        Ok(refreshed) => refreshed >= completed,
        // An unparseable stamp is "never scanned" (this code writes the field,
        // so garbage means absent): the result is unconsumed.
        Err(_) => false,
    }
}

/// `true` when a fresh repository listing should actually be SCANNED into the
/// catalog (materialize/expire discovered rows): the timed refresh is due, OR
/// the spec changed since the last reconciled generation, OR a
/// `catalog-scan-requested-at` token is pending ([`scan_requested_pending`]).
/// The generation arm is load-bearing for `catalog.retain` edits: a tightened
/// `perIdentity` recycles the bootstrap Job for a fresh listing
/// ([`bootstrap_recycle_due`]'s own generation arm), but gating the scan on
/// `refresh_due` alone then threw that fresh result away — the over-cap rows
/// only expired at the NEXT timed refresh (up to `refreshInterval` later), not
/// on the spec change that asked for it. The caller passes the PRE-reconcile
/// `status.observedGeneration` (the cached object), so the scan runs exactly
/// once per spec change. `scan_requested_token`/`_honored` are the live
/// annotation + status fields (`None` behaves byte-identically to before this
/// arm existed).
///
/// Deliberately [`scan_requested_pending`] (equality-retirement only, NO rate
/// limit), NOT [`scan_requested_due`]: this predicate gates scanning a listing
/// that ALREADY EXISTS (in-process, or from an already-succeeded bootstrap
/// Job), not launching new work against a possibly-unreachable backend — see
/// [`scan_requested_pending`]'s doc for why reusing the rate-limited predicate
/// here would wedge every pending token behind the launch-side attempt stamp.
#[allow(clippy::too_many_arguments)]
pub fn scan_due(
    generation: Option<i64>,
    observed_generation: Option<i64>,
    last_refresh_at: Option<&str>,
    interval: std::time::Duration,
    periodic_enabled: bool,
    scan_requested_token: Option<&str>,
    scan_requested_honored: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    if generation != observed_generation {
        return true;
    }
    // The initial scan runs on the generation arm above (first reconcile, spec change);
    // the timed re-scan only fires when periodic refresh is opted in.
    (periodic_enabled && refresh_due(last_refresh_at, interval, now))
        || scan_requested_pending(scan_requested_token, scan_requested_honored)
}

/// `true` when the *no-Job* path may (re-)create the bootstrap Job. The finished
/// Job normally lingers until [`bootstrap_recycle_due`] recycles it — but the
/// kube TTL controller can reap it first (`ttlSecondsAfterFinished`), and an
/// unconditional re-create on that wake would pin the catalog refresh cadence to
/// the Job TTL instead of `catalog.refreshInterval`. So: a repo that is not yet
/// `Ready` always proceeds (first bootstrap / failure retry), and a `Ready` repo
/// proceeds only when the same recycle predicate says a re-run is warranted
/// (refresh due, or the spec changed since the last result was taken).
///
/// Deliberate: a `Failed`/`Degraded` mover-bootstrapped repo keeps re-trying on
/// the Job-TTL cadence (default 1h) — a bounded, infrequent retry against a
/// backend that may have been fixed out-of-band (creds repaired, bucket
/// created). Unlike re-running *succeeded* work this converges, and the
/// in-process filesystem path's stricter `terminal_gate_holds` hard-stop keys
/// on a credential `resourceVersion` the mover path does not pin (yet).
#[allow(clippy::too_many_arguments)]
pub fn bootstrap_create_due(
    phase_is_ready: bool,
    generation: Option<i64>,
    observed_generation: Option<i64>,
    last_refresh_at: Option<&str>,
    interval: std::time::Duration,
    periodic_enabled: bool,
    scan_requested_token: Option<&str>,
    scan_requested_honored: Option<&str>,
    scan_requested_attempt_at: Option<&str>,
    scan_requested_retry_interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    if !phase_is_ready {
        return true;
    }
    bootstrap_recycle_due(
        true,
        generation,
        observed_generation,
        last_refresh_at,
        // No Job exists on this branch, so there is no unconsumed result to
        // protect — the timer arm keeps its plain refresh_due behavior.
        None,
        interval,
        periodic_enabled,
        scan_requested_token,
        scan_requested_honored,
        scan_requested_attempt_at,
        scan_requested_retry_interval,
        now,
    )
}

/// A materialized discovered row (one `origin: discovered` `Snapshot` CR of this
/// repository), as the planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogRow {
    /// Namespace the CR lives in.
    pub namespace: String,
    /// CR name.
    pub name: String,
    /// The kopia snapshot id (from the `snapshot-id` label).
    pub snapshot_id: String,
    /// The snapshot's end time (from `status.timing.endTime`), used for
    /// per-identity ordering. Rows written before timing was recorded sort oldest.
    pub end_time: Option<DateTime<Utc>>,
    /// The row's `username@hostname:path` ([`identity_key_parts`], from
    /// `status.snapshot.identity`), so a row outside the listing window can be
    /// ranked against its identity's `perIdentity` slots. `None` when the row
    /// records no source path (it is then unranked).
    pub identity: Option<String>,
    /// The identity hostname (`status.snapshot.identity.hostname`), so the
    /// placement pass can classify a row outside the listing window exactly as
    /// it would classify its entry. `None` when the row carries no identity.
    pub host: Option<String>,
}

/// What a scan decided: entries to materialize and rows to expire.
#[derive(Debug, Default)]
pub struct CatalogPlan<'a> {
    /// Listing entries that need a discovered `Snapshot` CR created.
    pub create: Vec<&'a SnapshotListEntry>,
    /// Existing rows to delete (namespace, name). Deleting a row never touches
    /// the kopia snapshot (discovered rows are forced `Retain`).
    pub expire: Vec<(String, String)>,
}

/// Decide creations and expiries. Pure — see the module docs for the rules.
///
/// `foreign_ignored_ids` (M4, multi-cluster shared repo: [`plan_placements`]'s
/// [`PlacementPass::foreign_ignored_ids`]) is filtered in the exact same spot as
/// `produced_ids`: a `ForeignIgnored`-decided entry is never eligible, so it never
/// consumes a `retain.perIdentity` slot, and — because it still appears in `listing`
/// (only `eligible` excludes it, not `listing`/`listed`) — any PRE-EXISTING discovered
/// row for it expires, on the exact same terms as any other row.
///
/// `row_foreign_ignored_ids` ([`PlacementPass::row_foreign_ignored_ids`]) is the same
/// decision for rows OUTSIDE the listing window, classified from the row's own
/// recorded hostname — so under `Capped`/`Partial` coverage a foreign row the window
/// cannot see expires exactly as it would under a complete listing.
///
/// The keep-set is built in two steps:
///
/// 1. **Window**: exactly as always — the most-recent `perIdentity` eligible listing
///    entries per identity ([`window_keep`]).
/// 2. **Out-of-window rows** (a row whose id is not in the FULL `listing`): kept only
///    when [`coverage`](ListingCoverage) cannot prove the snapshot gone, it is not
///    produced/foreign-ignored, it is within `maxAgeDays` by its own end time, and
///    — under `Capped` only — its identity still has a `perIdentity` slot the
///    window left free ([`out_of_window_candidates`], [`fill_row_slots`],
///    [`row_rank_cap`]). They can never displace a window keep, and under
///    `Partial` they are never ranked at all.
///
/// Every row whose id is not kept expires.
#[allow(clippy::too_many_arguments)]
pub fn plan_catalog<'a>(
    rows: &[CatalogRow],
    produced_ids: &BTreeSet<String>,
    foreign_ignored_ids: &BTreeSet<String>,
    row_foreign_ignored_ids: &BTreeSet<String>,
    listing: &'a [SnapshotListEntry],
    coverage: &ListingCoverage,
    retain: Option<&CatalogRetain>,
    now: DateTime<Utc>,
) -> CatalogPlan<'a> {
    let bounds = RetainBounds::new(retain, now);
    let window = window_keep(listing, produced_ids, foreign_ignored_ids, &bounds);

    let mut keep: BTreeMap<&str, Kept<'a>> = BTreeMap::new();
    for e in window.values().flatten() {
        keep.insert(e.id.as_str(), Kept::Entry(e));
    }

    let listed: BTreeSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    let row_filter = RowFilter {
        produced_ids,
        foreign_ignored_ids,
        row_foreign_ignored_ids,
        coverage,
        bounds: &bounds,
    };
    let candidates = out_of_window_candidates(rows, &listed, &row_filter);
    for id in fill_row_slots(candidates, &window, row_rank_cap(coverage, &bounds)) {
        keep.insert(id, Kept::Row);
    }

    let have: BTreeSet<&str> = rows.iter().map(|r| r.snapshot_id.as_str()).collect();
    let mut create: Vec<&SnapshotListEntry> = keep
        .values()
        .filter_map(|k| match k {
            Kept::Entry(e) => (!have.contains(e.id.as_str())).then_some(*e),
            Kept::Row => None,
        })
        .collect();
    // Newest-first creation order so a creation interrupted mid-batch has
    // materialized the most useful rows first.
    create.sort_by_key(|e| std::cmp::Reverse(e.end_time));

    // Every row whose id is not kept: in the listing but outside the window
    // keep-set (aged out, over the cap, produced, foreign-ignored), or out of the
    // window and either proven gone or beyond retain. All duplicate rows of a
    // kept id survive together.
    let expire = rows
        .iter()
        .filter(|r| !keep.contains_key(r.snapshot_id.as_str()))
        .map(|r| (r.namespace.clone(), r.name.clone()))
        .collect();

    CatalogPlan { create, expire }
}

/// Why a snapshot id is in [`plan_catalog`]'s keep-set. Only a listing entry can
/// be materialized, so `create` draws from [`Kept::Entry`] alone.
enum Kept<'a> {
    /// An eligible listing entry inside the window keep-set.
    Entry(&'a SnapshotListEntry),
    /// An existing row outside the window that could not be expired.
    Row,
}

/// `spec.catalog.retain`, resolved once per plan.
struct RetainBounds {
    /// `maxAgeDays` (only values ≥ 1 bound anything).
    max_age: Option<chrono::Duration>,
    /// `perIdentity` (negative values are ignored; `None` = unlimited).
    per_identity: Option<usize>,
    /// The plan's clock.
    now: DateTime<Utc>,
}

impl RetainBounds {
    fn new(retain: Option<&CatalogRetain>, now: DateTime<Utc>) -> Self {
        RetainBounds {
            max_age: retain
                .and_then(|r| r.max_age_days)
                .filter(|d| *d >= 1)
                .map(chrono::Duration::days),
            per_identity: retain
                .and_then(|r| r.per_identity)
                .filter(|n| *n >= 0)
                .map(|n| n as usize),
            now,
        }
    }

    /// Within `maxAgeDays` of `now` (strictly, as the window filter always was).
    fn within_age(&self, end_time: DateTime<Utc>) -> bool {
        self.max_age.is_none_or(|a| end_time + a > self.now)
    }
}

/// Step 1 of [`plan_catalog`]: the most-recent `perIdentity` eligible listing
/// entries per identity (eligible = not produced, not foreign-ignored, within
/// `maxAgeDays`). Keyed by [`identity_key`], so [`fill_row_slots`] can see how
/// many slots each identity already used.
fn window_keep<'a>(
    listing: &'a [SnapshotListEntry],
    produced_ids: &BTreeSet<String>,
    foreign_ignored_ids: &BTreeSet<String>,
    bounds: &RetainBounds,
) -> BTreeMap<String, Vec<&'a SnapshotListEntry>> {
    let mut by_identity: BTreeMap<String, Vec<&SnapshotListEntry>> = BTreeMap::new();
    for e in listing
        .iter()
        .filter(|e| !produced_ids.contains(&e.id))
        .filter(|e| !foreign_ignored_ids.contains(&e.id))
        .filter(|e| bounds.within_age(e.end_time))
    {
        by_identity
            .entry(identity_key(&e.source))
            .or_default()
            .push(e);
    }
    for entries in by_identity.values_mut() {
        entries.sort_by_key(|e| std::cmp::Reverse(e.end_time));
        entries.truncate(bounds.per_identity.unwrap_or(entries.len()));
    }
    by_identity
}

/// What an out-of-window row must pass to stay a keep candidate.
struct RowFilter<'p> {
    produced_ids: &'p BTreeSet<String>,
    foreign_ignored_ids: &'p BTreeSet<String>,
    row_foreign_ignored_ids: &'p BTreeSet<String>,
    coverage: &'p ListingCoverage,
    bounds: &'p RetainBounds,
}

impl RowFilter<'_> {
    fn admits(&self, row: &CatalogRow) -> bool {
        let id = row.snapshot_id.as_str();
        !self.produced_ids.contains(id)
            && !self.foreign_ignored_ids.contains(id)
            && !self.row_foreign_ignored_ids.contains(id)
            // No recorded end time: its age cannot be proven, so it passes.
            && row.end_time.is_none_or(|t| self.bounds.within_age(t))
            && presence_unrefuted(self.coverage, id)
    }
}

/// `true` unless `coverage` PROVES the snapshot `id` is gone from the repository.
/// Only ever asked about ids absent from the listing window.
fn presence_unrefuted(coverage: &ListingCoverage, id: &str) -> bool {
    match coverage {
        // Absent from a complete listing = deleted repository-side.
        ListingCoverage::Complete => false,
        // `false` is exact; a rare false-positive `true` only keeps a row.
        ListingCoverage::Capped { present } => present.contains(id),
        // Membership unknown: cannot prove it gone.
        ListingCoverage::Partial { .. } => true,
    }
}

/// Rows whose id is not in the full listing, collapsed to ONE row per snapshot id
/// (the newest `end_time`, so duplicates share a single slot), filtered through
/// [`RowFilter::admits`].
fn out_of_window_candidates<'r>(
    rows: &'r [CatalogRow],
    listed: &BTreeSet<&str>,
    filter: &RowFilter<'_>,
) -> Vec<&'r CatalogRow> {
    let mut newest: BTreeMap<&str, &CatalogRow> = BTreeMap::new();
    for r in rows
        .iter()
        .filter(|r| !listed.contains(r.snapshot_id.as_str()))
    {
        let slot = newest.entry(r.snapshot_id.as_str()).or_insert(r);
        if r.end_time > slot.end_time {
            *slot = r;
        }
    }
    newest.into_values().filter(|r| filter.admits(r)).collect()
}

/// The `perIdentity` cap out-of-window rows are ranked against, per coverage.
///
/// Ranking a row against its identity's window keeps is only sound when the
/// window IS that identity's newest-first prefix — then "the slots the window
/// left free" really are the next-newest snapshots. That holds for `Capped`
/// (only a mover that orders its window fairly ships a digest).
///
/// Under `Partial` it does not: an old mover's window is kopia's oldest-first
/// per-source slice, and absent rows can't be refuted, so ranking would expire
/// rows for NEWER, still-present snapshots while keeping older ones (#476
/// review). There `perIdentity` stops at the window; `maxAgeDays`, decided from
/// each row's own end time, still bounds out-of-window rows.
fn row_rank_cap(coverage: &ListingCoverage, bounds: &RetainBounds) -> Option<usize> {
    match coverage {
        // No out-of-window row is ever a candidate under Complete.
        ListingCoverage::Complete | ListingCoverage::Capped { .. } => bounds.per_identity,
        ListingCoverage::Partial { .. } => None,
    }
}

/// Step 2 of [`plan_catalog`]: candidate rows take only the `perIdentity` slots
/// the window left for their identity, newest end time first (ties by id). A row
/// with no identity cannot be ranked, so it is kept without consuming a slot.
fn fill_row_slots<'r>(
    candidates: Vec<&'r CatalogRow>,
    window: &BTreeMap<String, Vec<&SnapshotListEntry>>,
    per_identity: Option<usize>,
) -> Vec<&'r str> {
    let mut by_identity: BTreeMap<Option<&str>, Vec<&CatalogRow>> = BTreeMap::new();
    for r in candidates {
        by_identity
            .entry(r.identity.as_deref())
            .or_default()
            .push(r);
    }
    let mut kept = Vec::new();
    for (identity, mut rows) in by_identity {
        let free = match identity {
            None => usize::MAX,
            Some(key) => {
                let used = window.get(key).map_or(0, Vec::len);
                per_identity.map_or(usize::MAX, |n| n.saturating_sub(used))
            }
        };
        rows.sort_by(|a, b| {
            b.end_time
                .cmp(&a.end_time)
                .then_with(|| a.snapshot_id.cmp(&b.snapshot_id))
        });
        kept.extend(rows.into_iter().take(free).map(|r| r.snapshot_id.as_str()));
    }
    kept
}

/// Extract this repository's discovered rows from a `Snapshot` LIST (rows carry
/// the `(repository-uid, snapshot-id)` labels). Pure.
pub fn rows_for(repo_uid: &str, snapshots: &[Snapshot]) -> Vec<CatalogRow> {
    snapshots
        .iter()
        .filter_map(|s| {
            let labels = s.labels();
            if labels.get(ORIGIN_LABEL).map(String::as_str)
                != Some(kopiur_api::Origin::Discovered.label_value())
            {
                return None;
            }
            if labels.get(REPOSITORY_UID_LABEL).map(String::as_str) != Some(repo_uid) {
                return None;
            }
            let id = labels.get(SNAPSHOT_ID_LABEL)?.clone();
            let end_time = s
                .status
                .as_ref()
                .and_then(|st| st.timing.as_ref())
                .and_then(|t| t.end_time.as_deref())
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&Utc));
            let recorded = s
                .status
                .as_ref()
                .and_then(|st| st.snapshot.as_ref())
                .map(|i| &i.identity);
            let identity = recorded.and_then(|i| {
                i.source_path
                    .as_deref()
                    .map(|path| identity_key_parts(&i.username, &i.hostname, path))
            });
            Some(CatalogRow {
                namespace: s.namespace().unwrap_or_default(),
                name: s.name_any(),
                snapshot_id: id,
                end_time,
                identity,
                host: recorded.map(|i| i.hostname.clone()),
            })
        })
        .collect()
}

/// The repository CR a scan runs for, for matching produced `Snapshot` CRs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOwner<'a> {
    /// A namespaced `Repository`.
    Repository {
        /// CR name.
        name: &'a str,
        /// CR namespace.
        namespace: &'a str,
    },
    /// A cluster-scoped `ClusterRepository`.
    ClusterRepository {
        /// CR name.
        name: &'a str,
    },
}

impl ScanOwner<'_> {
    fn kind(&self) -> RepositoryKind {
        match self {
            ScanOwner::Repository { .. } => RepositoryKind::Repository,
            ScanOwner::ClusterRepository { .. } => RepositoryKind::ClusterRepository,
        }
    }
}

/// The kopia snapshot ids of scheduled/manual/adopted/replicated `Snapshot`
/// CRs that resolve to this repository CR. These are this cluster's *produced*
/// (or adopted-into-managed, or replication-copied) snapshots: a rescan must
/// never duplicate them as discovered rows. Origin uses
/// [`crate::snapshot::resolve_origin`]'s precedence (status, then label,
/// default manual; unparseable ⇒ conservative suppression) — NOT the label
/// alone, because a bare `kubectl create` manual Snapshot may never carry the
/// origin label. Pure.
///
/// A row contributes its id through either of two arms:
/// - **status arm**: `status.resolved.repository` (or the owner reference — the
///   same derivation `Restore` and the kubectl plugin use) matches `owner`, and
///   `status.snapshot.kopiaSnapshotID` is set;
/// - **label arm**: the controller-stamped `REPOSITORY_UID_LABEL` equals this
///   repository's live `repo_uid` and `SNAPSHOT_ID_LABEL` is present. Adopted
///   rows carry both labels from CREATION (`adoption::build_adopted_snapshot`)
///   but resolve no repository ref until their status patch lands — without
///   this arm, a scan in that window re-materializes a just-adopted id as a
///   discovered row, which the next adoption pass deletes again (churn).
///
/// Trust model: labels are user-forgeable, but this arm can only SUPPRESS a
/// discovered row for the forged id — it never deletes anything and never
/// grants GFS participation (`snapshot_policy::retention_view` still requires
/// controller-written `status.snapshot` provenance). The status arm remains the
/// primary classifier once status lands.
pub fn produced_ids_for(
    owner: ScanOwner<'_>,
    repo_uid: &str,
    snapshots: &[Snapshot],
) -> BTreeSet<String> {
    use kopiur_api::Origin;
    snapshots
        .iter()
        .filter(|s| match crate::snapshot::resolve_origin(s) {
            // Adopted ids must never re-materialize as discovered rows either;
            // nor replicated copies — the copy CR *is* the row for its
            // dest-side manifest, so its id counting as "produced" is the
            // suppression that stops a rescan minting a duplicate discovered
            // twin for every copy.
            Some(Origin::Scheduled | Origin::Manual | Origin::Adopted | Origin::Replicated) => true,
            Some(Origin::Discovered) => false,
            // Unparseable origin marker: conservative SUPPRESSION. Counting the
            // id as produced can only prevent a duplicate discovered row from
            // being minted — it never deletes anything and never grants GFS
            // participation — while NOT counting it would re-materialize a row
            // this build cannot classify as a second, competing CR.
            None => true,
        })
        .filter_map(|s| {
            let status_arm = || {
                let rref = repository_ref_for(s)?;
                if rref.kind != owner.kind() {
                    return None;
                }
                let matches = match owner {
                    ScanOwner::Repository { name, namespace } => {
                        let ref_ns = rref
                            .namespace
                            .clone()
                            .or_else(|| s.namespace())
                            .unwrap_or_default();
                        rref.name == name && ref_ns == namespace
                    }
                    ScanOwner::ClusterRepository { name } => rref.name == name,
                };
                if !matches {
                    return None;
                }
                s.status
                    .as_ref()
                    .and_then(|st| st.snapshot.as_ref())
                    .map(|i| i.kopia_snapshot_id.clone())
            };
            let label_arm = || {
                let labels = s.labels();
                if labels.get(REPOSITORY_UID_LABEL).map(String::as_str) != Some(repo_uid) {
                    return None;
                }
                labels
                    .get(SNAPSHOT_ID_LABEL)
                    .filter(|id| !id.is_empty())
                    .cloned()
            };
            status_arm().or_else(label_arm)
        })
        .collect()
}

/// Where discovered rows are created.
pub enum Placement<'a> {
    /// A namespaced `Repository`: always its own namespace.
    Namespace(&'a str),
    /// A `ClusterRepository`: the namespace named by the snapshot identity's
    /// hostname when it exists and passes the tenancy gate, else
    /// `catalog.fallbackNamespace`, else the entry is skipped (ADR §2.3).
    Cluster {
        /// The tenancy gate an identity-hostname namespace must pass.
        allowed: &'a AllowedNamespaces,
        /// `catalog.fallbackNamespace` for identities that don't.
        fallback: Option<&'a str>,
    },
}

/// Where the identity-aware placement pass ([`plan_placements`]) landed one
/// hostname, for the materialize loop in [`scan`] to consult (it no longer does
/// its own placement IO).
#[derive(Debug, PartialEq, Eq)]
pub enum PlacementDecision {
    /// Materialize into this namespace.
    Place(String),
    /// Skip + a `DiscoveredSnapshotUnplaced` Warning event — a genuine
    /// misconfiguration (no allowed namespace AND no fallback).
    Unplaced,
    /// Skip + count towards `foreign`; NEVER a Warning — expected and routine on
    /// a repository shared across clusters.
    ForeignIgnored,
}

/// Where a discovered snapshot lands under a `ClusterRepository`'s cross-namespace
/// placement (ADR §2.3), extended for a repository shared across clusters: an entry
/// another cluster wrote is either dropped (`ForeignSnapshots::Ignore`) or collected
/// in `catalog.fallbackNamespace` (`ForeignSnapshots::Fallback`) — see
/// [`classify_hostname`].
///
/// `ns_allowed`: the candidate namespace ([`HostClass::Bare`]/[`HostClass::OwnCluster`]'s
/// `namespace`) exists AND passes `allowedNamespaces`; meaningless for
/// [`HostClass::ForeignCluster`] (no candidate namespace to check) — callers pass
/// `false`.
///
/// `cluster_mode`: whether the consuming repository actually has
/// `identityDefaults.cluster` set. Load-bearing for [`HostClass::Bare`]:
/// `classify_hostname` returns `Bare` BOTH when cluster identity is off (every
/// hostname reads as legacy) AND when it's on but this particular hostname has no
/// `.` — those two situations must not be conflated, or turning cluster identity on
/// would silently change what happens to an already-disallowed bare host. With
/// cluster identity OFF there is no "foreign" concept at all (the validator rejects
/// `foreignSnapshots` in that state, so `foreign` is always the default `Ignore`
/// here too) — a disallowed `Bare` host falls straight to fallback/unplaced exactly
/// as [`crate::cluster_repository`]'s pre-M4 `placement_namespace` always did. With
/// cluster identity ON, an unrecognized bare hostname is treated the same as an
/// explicitly foreign one under `foreign` (a repository with cluster identity turned
/// on cannot tell "a snapshot written before cluster identity existed" from
/// "another party's" once the namespace it names isn't ours): `Ignore` skips it;
/// `Fallback` behaves exactly like the `OwnCluster`/disallowed case below.
///
/// Exhaustive match, no `_ =>`.
pub fn decide_cluster_placement(
    class: HostClass<'_>,
    ns_allowed: bool,
    cluster_mode: bool,
    foreign: ForeignSnapshots,
    fallback: Option<&str>,
) -> PlacementDecision {
    fn fallback_or_unplaced(fallback: Option<&str>) -> PlacementDecision {
        match fallback {
            Some(f) => PlacementDecision::Place(f.to_string()),
            None => PlacementDecision::Unplaced,
        }
    }
    match class {
        HostClass::Bare { namespace } => {
            if ns_allowed {
                return PlacementDecision::Place(namespace.to_string());
            }
            if cluster_mode && matches!(foreign, ForeignSnapshots::Ignore) {
                return PlacementDecision::ForeignIgnored;
            }
            fallback_or_unplaced(fallback)
        }
        HostClass::OwnCluster { namespace } => {
            if ns_allowed {
                PlacementDecision::Place(namespace.to_string())
            } else {
                fallback_or_unplaced(fallback)
            }
        }
        HostClass::ForeignCluster { .. } => match foreign {
            ForeignSnapshots::Ignore => PlacementDecision::ForeignIgnored,
            ForeignSnapshots::Fallback => fallback_or_unplaced(fallback),
        },
    }
}

/// Where a discovered snapshot lands under a namespaced `Repository`: always its
/// own `namespace` for [`HostClass::Bare`]/[`HostClass::OwnCluster`] — a repository's
/// own namespace needs no tenancy gate, unlike a `ClusterRepository`'s cross-namespace
/// placement. [`HostClass::ForeignCluster`] is ALWAYS `ForeignIgnored`, regardless of
/// `catalog.foreignSnapshots`: a namespaced `Repository` has no `fallbackNamespace`
/// concept, so even a `Fallback` policy value somehow reaching here (the validator
/// rejects that combination on a non-cluster-scoped repository; this is a defensive
/// backstop) must never fall through to materializing a foreign entry into the repo's
/// own namespace by accident.
///
/// Exhaustive match, no `_ =>`.
pub fn decide_namespace_placement(class: HostClass<'_>, namespace: &str) -> PlacementDecision {
    match class {
        HostClass::Bare { .. } | HostClass::OwnCluster { .. } => {
            PlacementDecision::Place(namespace.to_string())
        }
        HostClass::ForeignCluster { .. } => PlacementDecision::ForeignIgnored,
    }
}

/// Every distinct candidate namespace name ([`HostClass::Bare`]/[`HostClass::OwnCluster`]'s
/// `namespace`) that at least one entry in `listing` needs a tenancy-gate answer for,
/// under `cluster`. Thin helper so [`scan`] knows exactly which (cached) `Namespace`
/// GETs to perform; [`plan_placements`] then takes the resolved answers as a plain
/// map, so it stays pure and unit-testable with a stub. Pure.
///
/// Also covers the hostnames of `rows` OUTSIDE the listing window
/// ([`out_of_window_row_hosts`]), which [`plan_placements`] classifies too.
pub fn candidate_namespaces<'a>(
    listing: &'a [SnapshotListEntry],
    rows: &'a [CatalogRow],
    cluster: Option<&str>,
) -> BTreeSet<&'a str> {
    listing
        .iter()
        .map(|e| e.source.host.as_str())
        .chain(out_of_window_row_hosts(listing, rows).map(|(_, host)| host))
        .filter_map(|host| match classify_hostname(host, cluster) {
            HostClass::Bare { namespace } | HostClass::OwnCluster { namespace } => Some(namespace),
            HostClass::ForeignCluster { .. } => None,
        })
        .collect()
}

/// `(snapshot id, recorded hostname)` of every row whose id is NOT in `listing`
/// (the window) and that records a hostname. Pure.
pub fn out_of_window_row_hosts<'a>(
    listing: &[SnapshotListEntry],
    rows: &'a [CatalogRow],
) -> impl Iterator<Item = (&'a str, &'a str)> {
    let listed: BTreeSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    rows.iter().filter_map(move |r| {
        let host = r.host.as_deref()?;
        (!listed.contains(r.snapshot_id.as_str())).then_some((r.snapshot_id.as_str(), host))
    })
}

/// Outcome of the identity-aware placement pass ([`plan_placements`]) over a FULL
/// kopia listing — see the module docs for the pipeline this feeds into.
#[derive(Debug, Default)]
pub struct PlacementPass {
    /// Per-hostname decision the materialize loop in [`scan`] consults.
    pub decisions: BTreeMap<String, PlacementDecision>,
    /// Kopia ids of listing entries whose host decided [`PlacementDecision::ForeignIgnored`] —
    /// fed to [`plan_catalog`] exactly like `produced_ids`.
    pub foreign_ignored_ids: BTreeSet<String>,
    /// Entries this scan counted as foreign: every foreign-SUFFIXED entry, plus
    /// bare-disallowed hosts only when they decided [`PlacementDecision::ForeignIgnored`]
    /// (under `Fallback`, a bare-disallowed host materializes into the fallback and is
    /// NOT counted — see the `ForeignSnapshots` doc in `common/cache.rs`, which states
    /// the same rule). Feeds `status.catalog.foreignSnapshotCount` /
    /// `kopiur_repo_foreign_snapshots` (plus any count the mover's prefilter already
    /// dropped before this pass ever saw them — the caller adds that in, never
    /// double-counted).
    pub foreign_count: i64,
    /// Bounded top-N (by count desc) foreign-suffix breakdown for the scan's info
    /// log — NEVER surfaced in status (cardinality is foreign-writer-controlled).
    /// Keyed by the [`HostClass::ForeignCluster`] suffix, or the full hostname for a
    /// bare host treated as foreign (it carries no suffix).
    pub foreign_suffix_counts: BTreeMap<String, i64>,
    /// Snapshot ids of discovered rows OUTSIDE the listing window whose recorded
    /// hostname decided [`PlacementDecision::ForeignIgnored`] — the same decision
    /// their entry would get, so under `Capped`/`Partial` coverage such a row
    /// expires exactly as it would under a complete listing. Fed to
    /// [`plan_catalog`]; never counted in `foreign_count` (rows are not listing
    /// snapshots).
    pub row_foreign_ignored_ids: BTreeSet<String>,
}

/// The placement inputs that do not vary per hostname.
struct PlacementRules<'p> {
    cluster: Option<&'p str>,
    cluster_mode: bool,
    foreign: ForeignSnapshots,
    placement: &'p Placement<'p>,
    ns_allowed: &'p BTreeMap<String, bool>,
}

impl PlacementRules<'_> {
    /// Classify + decide one hostname. Pure.
    fn decide(&self, host: &str) -> PlacementDecision {
        let class = classify_hostname(host, self.cluster);
        match self.placement {
            Placement::Namespace(ns) => decide_namespace_placement(class, ns),
            Placement::Cluster { fallback, .. } => {
                // The tenancy gate itself (`allowedNamespaces`) was already applied by
                // the caller when it resolved `ns_allowed`; this pure pass just reads
                // the answer for the candidate namespace `class` names.
                let candidate_allowed = match class {
                    HostClass::Bare { namespace } | HostClass::OwnCluster { namespace } => {
                        self.ns_allowed.get(namespace).copied().unwrap_or(false)
                    }
                    HostClass::ForeignCluster { .. } => false,
                };
                decide_cluster_placement(
                    class,
                    candidate_allowed,
                    self.cluster_mode,
                    self.foreign,
                    *fallback,
                )
            }
        }
    }

    /// The foreign-cluster suffix `host` carries, if any.
    fn foreign_suffix(&self, host: &str) -> Option<String> {
        match classify_hostname(host, self.cluster) {
            HostClass::ForeignCluster { suffix } => Some(suffix.to_string()),
            HostClass::Bare { .. } | HostClass::OwnCluster { .. } => None,
        }
    }
}

/// Run the identity-aware placement pass over a FULL kopia `listing`, BEFORE
/// [`plan_catalog`] (see the module docs). Pure: `ns_allowed` is the tenancy-gate
/// answer for every [`candidate_namespaces`] entry, ALREADY resolved by the caller
/// (a cached `Namespace` GET + [`validate::validate_consumer_against_cluster_repo`]
/// for [`scan`]; a stub in tests) — no IO happens here.
///
/// `rows` outside the listing window are classified from their recorded hostname
/// with the same decision functions ([`PlacementPass::row_foreign_ignored_ids`]);
/// they add no entry to `decisions` (only listing entries are ever created).
pub fn plan_placements(
    listing: &[SnapshotListEntry],
    rows: &[CatalogRow],
    cluster: Option<&str>,
    foreign: ForeignSnapshots,
    placement: &Placement<'_>,
    ns_allowed: &BTreeMap<String, bool>,
) -> PlacementPass {
    let rules = PlacementRules {
        cluster,
        cluster_mode: cluster.is_some_and(|c| !c.is_empty()),
        foreign,
        placement,
        ns_allowed,
    };

    // Pass 1: one decision per DISTINCT hostname (a host's classification/decision
    // never varies across its entries within one scan).
    let mut decisions: BTreeMap<String, PlacementDecision> = BTreeMap::new();
    let mut foreign_suffix_by_host: BTreeMap<String, Option<String>> = BTreeMap::new();
    for entry in listing {
        let host = entry.source.host.as_str();
        if decisions.contains_key(host) {
            continue;
        }
        foreign_suffix_by_host.insert(host.to_string(), rules.foreign_suffix(host));
        decisions.insert(host.to_string(), rules.decide(host));
    }
    let row_foreign_ignored_ids = out_of_window_row_hosts(listing, rows)
        .filter(|(_, host)| match decisions.get(*host) {
            Some(decided) => *decided == PlacementDecision::ForeignIgnored,
            None => rules.decide(host) == PlacementDecision::ForeignIgnored,
        })
        .map(|(id, _)| id.to_string())
        .collect();

    // Pass 2: per-ENTRY accounting (a host with N entries contributes N to
    // `foreign_count`/the suffix breakdown — `status.catalog.foreignSnapshotCount`
    // counts snapshots, not hosts).
    let mut foreign_ignored_ids: BTreeSet<String> = BTreeSet::new();
    let mut foreign_count: i64 = 0;
    let mut foreign_suffix_counts: BTreeMap<String, i64> = BTreeMap::new();
    for entry in listing {
        let host = entry.source.host.as_str();
        let Some(decision) = decisions.get(host) else {
            // Invariant: pass 1 above classified every distinct host in `listing`.
            // Never observed; defensive rather than a panic in a reconcile path.
            tracing::error!(
                host,
                "no placement decision cached for a listing host (bug)"
            );
            continue;
        };
        let foreign_suffix = foreign_suffix_by_host.get(host).cloned().flatten();
        let is_foreign = foreign_suffix.is_some() || *decision == PlacementDecision::ForeignIgnored;
        if is_foreign {
            foreign_count += 1;
            let key = foreign_suffix.unwrap_or_else(|| host.to_string());
            *foreign_suffix_counts.entry(key).or_insert(0) += 1;
        }
        if *decision == PlacementDecision::ForeignIgnored {
            foreign_ignored_ids.insert(entry.id.clone());
        }
    }

    PlacementPass {
        decisions,
        foreign_ignored_ids,
        foreign_count,
        foreign_suffix_counts,
        row_foreign_ignored_ids,
    }
}

/// What a [`scan`] did, for the caller's status patch / metrics / events.
#[derive(Debug)]
pub struct ScanOutcome {
    /// How much of the repository this scan's listing spoke for (the
    /// `status.catalog.coverage` value, as of this scan).
    pub coverage: kopiur_api::repository::CatalogCoverage,
    /// Planned expiries whose delete failed (never 404s, which are done). A
    /// non-zero count makes [`scan`] return [`Error::CatalogExpiryIncomplete`]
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
/// `cluster` is the consuming repository's `identityDefaults.cluster` (`Repository`
/// or `ClusterRepository`; `None` when the repository has no cluster identity set).
#[allow(clippy::too_many_arguments)]
pub async fn scan(
    ctx: &Context,
    owner: ScanOwner<'_>,
    owner_ref: OwnerReference,
    repo_uid: &str,
    placement: Placement<'_>,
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
    let rows = rows_for(repo_uid, &all_snapshots);
    let produced_ids = produced_ids_for(owner, repo_uid, &all_snapshots);

    // Identity-aware placement pass over the FULL listing (plus the hostnames of
    // rows outside the listing window), BEFORE plan_catalog (see the module docs):
    // thin IO here (one cached `Namespace` GET per distinct candidate namespace,
    // only for the `Cluster` placement kind), then the pure decision in
    // `plan_placements`.
    let foreign = CatalogBounds::effective_foreign_snapshots(catalog);
    let mut ns_allowed: BTreeMap<String, bool> = BTreeMap::new();
    if let Placement::Cluster { allowed, .. } = &placement {
        for candidate in candidate_namespaces(listing, placement_rows(coverage, &rows), cluster) {
            let ns_api: Api<Namespace> = Api::all(ctx.client.clone());
            let labels = ns_api
                .get_opt(candidate)
                .await?
                .map(|n| n.metadata.labels.unwrap_or_default());
            let ok = labels.as_ref().is_some_and(|l| {
                validate::validate_consumer_against_cluster_repo(
                    candidate,
                    repo_name,
                    allowed,
                    Some(l),
                )
                .is_ok()
            });
            ns_allowed.insert(candidate.to_string(), ok);
        }
    }
    let pass = plan_placements(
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

/// How many expiry deletes may be in flight at once. Bounded so the first scan
/// after an upgrade (which may reclaim tens of thousands of stale rows, #476)
/// is fast without flooding the apiserver.
const EXPIRY_CONCURRENCY: usize = 16;

/// Delete every planned expiry with bounded concurrency. Never aborts on the
/// first error: every delete is attempted and the failures are counted.
async fn expire_rows(ctx: &Context, expire: &[(String, String)]) -> ExpiryTally {
    use futures::StreamExt;
    // Materialize owned futures first: a lazy `map` closure held across the
    // `.await` below trips rustc's higher-ranked `Send` inference for the
    // reconciler future ("FnOnce is not general enough").
    let deletes: Vec<_> = expire
        .iter()
        .map(|(ns, name)| {
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
            let name = name.clone();
            async move {
                let params = DeleteParams::default();
                classify_expiry_delete(api.delete(&name, &params).await)
            }
        })
        .collect();
    let results: Vec<ExpiryDelete> = futures::stream::iter(deletes)
        .buffer_unordered(EXPIRY_CONCURRENCY)
        .collect()
        .await;
    let mut tally = ExpiryTally::default();
    for r in results {
        tally.record(r);
    }
    tally
}

/// What one expiry delete amounted to.
#[derive(Debug, PartialEq, Eq)]
enum ExpiryDelete {
    /// The CR was deleted.
    Deleted,
    /// 404: already gone — the goal state, not a failure.
    AlreadyGone,
    /// Anything else; carries the error for the aggregated message.
    Failed(String),
}

/// Classify one expiry delete's result. Pure.
fn classify_expiry_delete<T>(res: std::result::Result<T, kube::Error>) -> ExpiryDelete {
    match res {
        Ok(_) => ExpiryDelete::Deleted,
        Err(kube::Error::Api(ae)) if ae.code == 404 => ExpiryDelete::AlreadyGone,
        Err(e) => ExpiryDelete::Failed(e.to_string()),
    }
}

/// Aggregate of one scan's expiry deletes.
#[derive(Debug, Default)]
struct ExpiryTally {
    expired: i64,
    failed: i64,
    first_error: Option<String>,
}

impl ExpiryTally {
    fn record(&mut self, d: ExpiryDelete) {
        match d {
            ExpiryDelete::Deleted => self.expired += 1,
            ExpiryDelete::AlreadyGone => {}
            ExpiryDelete::Failed(e) => {
                self.failed += 1;
                self.first_error.get_or_insert(e);
            }
        }
    }

    /// `Err` when any delete failed (after all were attempted), so the caller
    /// does not mark the scan refreshed and the retry finishes the reclaim.
    fn check(self, attempted: i64) -> Result<()> {
        if self.failed == 0 {
            return Ok(());
        }
        Err(Error::CatalogExpiryIncomplete {
            failed: self.failed,
            attempted,
            first_error: self.first_error.unwrap_or_default(),
        })
    }
}

/// The coverage as a log value: the variant, plus why when membership was
/// unknown (a digest can be large, so `Capped` never prints it).
fn coverage_detail(coverage: &ListingCoverage) -> String {
    match coverage {
        ListingCoverage::Complete => "Complete".to_string(),
        ListingCoverage::Capped { present } => format!("Capped ({} ids)", present.len()),
        ListingCoverage::Partial { reason } => format!("Partial ({reason:?})"),
    }
}

/// The operator-facing fix for a [`ListingCoverage::Partial`] scan. Pure;
/// exhaustive so a new reason cannot ship without its remedy.
fn partial_remedy(reason: &PartialReason) -> String {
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
    }
}

/// ONE warning per `Partial` scan (issue #476): the state that used to leak
/// discovered rows silently. `Complete`/`Capped` are healthy and say nothing
/// here (the summary line carries the coverage).
fn warn_if_partial(repo_name: &str, coverage: &ListingCoverage) {
    match coverage {
        ListingCoverage::Complete | ListingCoverage::Capped { .. } => {}
        ListingCoverage::Partial { reason } => tracing::warn!(
            repo = repo_name,
            coverage = %coverage_detail(coverage),
            fix = %partial_remedy(reason),
            "catalog coverage is Partial: discovered Snapshots whose kopia snapshots were \
             deleted will not be removed this scan (spec.catalog.retain still applies)"
        ),
    }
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

/// The create half of [`scan`]: materialize every planned entry, placement-
/// routed, with the `kopiur-meta` decode aggregate-counted and per-entry 4xx
/// rejections SKIPPED (one bad entry used to re-wedge every pass at the `?`).
/// Non-4xx errors still abort — the whole pass would fail anyway and a retry
/// can genuinely fix them.
async fn create_discovered_rows(
    ctx: &Context,
    owner_ref: &OwnerReference,
    repo_name: &str,
    repo_uid: &str,
    plan: &CatalogPlan<'_>,
    pass: &PlacementPass,
    outcome: &mut ScanOutcome,
) -> Result<()> {
    for entry in &plan.create {
        let host = entry.source.host.as_str();
        let target_ns = match pass.decisions.get(host) {
            Some(PlacementDecision::Place(ns)) => ns.clone(),
            Some(PlacementDecision::Unplaced) | None => {
                outcome.unplaced_hosts.insert(host.to_string());
                continue;
            }
            // Excluded from `plan.create` via `foreign_ignored_ids`; this arm
            // is defensive (never actually reached).
            Some(PlacementDecision::ForeignIgnored) => continue,
        };
        let recorded = decode_recorded_counted(entry, outcome);
        match materialize_discovered(
            ctx,
            owner_ref,
            &target_ns,
            repo_name,
            repo_uid,
            entry,
            recorded.as_ref(),
        )
        .await
        {
            Ok(()) => outcome.created += 1,
            // A 4xx is THIS entry's problem (a schema-invalid name/field the
            // apiserver rejects) — skip it so one bad entry no longer wedges
            // the scan.
            Err(Error::Kube(kube::Error::Api(ae))) if (400..500).contains(&ae.code) => {
                outcome.create_failed += 1;
                if outcome.create_failed == 1 {
                    tracing::warn!(
                        repo = repo_name,
                        namespace = %target_ns,
                        entry = %entry.id,
                        code = ae.code,
                        reason = %ae.message,
                        "API server rejected a discovered snapshot; skipping it (only the first is \
                         logged; see the scan summary for the total)"
                    );
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The backfill half of [`scan`]: an already-materialized (or pre-feature
/// produced) CR whose kopia snapshot NOW shows decodable `kopiur-meta` gains
/// `status.recorded` (+ description) via a targeted patch ([`backfill_patch`])
/// — issued ONLY while absent, so the steady state plans no write (no status
/// churn, and these patches never touch the conditions array). Matched by
/// `status.snapshot.kopiaSnapshotID`, which covers discovered AND produced
/// rows. Returns the count of failed patches (opportunistic: a rejected
/// backfill never wedges the scan).
async fn backfill_recorded_meta(
    ctx: &Context,
    repo_name: &str,
    listing: &[SnapshotListEntry],
    all_snapshots: &[Snapshot],
    outcome: &mut ScanOutcome,
) -> i64 {
    let mut by_kopia_id: BTreeMap<&str, Vec<&Snapshot>> = BTreeMap::new();
    for s in all_snapshots {
        // Never patch a row that is already being deleted.
        if s.metadata.deletion_timestamp.is_some() {
            continue;
        }
        if let Some(id) = s
            .status
            .as_ref()
            .and_then(|st| st.snapshot.as_ref())
            .map(|i| i.kopia_snapshot_id.as_str())
            .filter(|id| !id.is_empty())
        {
            by_kopia_id.entry(id).or_default().push(s);
        }
    }
    let mut backfill_failed: i64 = 0;
    for entry in listing {
        let Some(crs) = by_kopia_id.get(entry.id.as_str()) else {
            continue;
        };
        if crs
            .iter()
            .all(|s| s.status.as_ref().is_none_or(|st| st.recorded.is_some()))
        {
            continue; // steady state: nothing lacks `recorded`.
        }
        if decode_recorded_counted(entry, outcome).is_none() {
            continue;
        }
        for cr in crs {
            let Some(patch) = backfill_patch(entry, cr) else {
                continue;
            };
            let ns = cr.namespace().unwrap_or_default();
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &ns);
            match io::patch_status(&api, &cr.name_any(), patch).await {
                Ok(()) => outcome.backfilled += 1,
                Err(e) => {
                    backfill_failed += 1;
                    if backfill_failed == 1 {
                        tracing::warn!(
                            repo = repo_name,
                            snapshot = %cr.name_any(),
                            namespace = %ns,
                            error = %e,
                            "could not backfill recorded metadata; skipping (only the first failure is \
                             logged; see the scan summary for the total)"
                        );
                    }
                }
            }
        }
    }
    backfill_failed
}

/// Decode an entry's recorded mover identity with the decode problems
/// aggregate-counted on `outcome` — never per-entry logged, because the tag
/// value is foreign-writer-controlled. Shared by the create and backfill loops
/// so the counting rule cannot fork.
fn decode_recorded_counted(
    entry: &SnapshotListEntry,
    outcome: &mut ScanOutcome,
) -> Option<kopiur_api::RecordedSnapshotMeta> {
    match recorded_from_entry(entry) {
        kopiur_api::MetaTagDecode::Decoded(meta) => Some(meta),
        kopiur_api::MetaTagDecode::Absent => None,
        kopiur_api::MetaTagDecode::UnsupportedSchema { .. } => {
            outcome.meta_unsupported += 1;
            None
        }
        kopiur_api::MetaTagDecode::Malformed { .. } => {
            outcome.meta_malformed += 1;
            None
        }
    }
}

/// Decode the `kopiur-meta` tag off one listing entry — the single funnel for
/// BOTH wires: an in-process listing's entries carry the raw manifest keys
/// (`tag:kopiur-meta`), while bootstrap-result entries were normalized by the
/// mover to the bare key with the raw user tags cleared
/// (`kopiur_mover::bootstrap::slim_catalog_entry`). [`kopiur_api::decode_meta_tag`]
/// accepts both key shapes, so neither wire needs its own decode path.
pub fn recorded_from_entry(entry: &SnapshotListEntry) -> kopiur_api::MetaTagDecode {
    kopiur_api::decode_meta_tag(&entry.tags)
}

/// Byte cap on the kopia description copied onto a `Snapshot` CR
/// (char-boundary-safe; also stated in the CRD field doc). The description is
/// foreign-writer-controlled repository data — a multi-MB value must never 4xx
/// the CR write.
pub const DESCRIPTION_CAP_BYTES: usize = 1024;

/// The (capped) description a listing entry contributes to a CR, `None` when empty.
fn entry_description(entry: &SnapshotListEntry) -> Option<String> {
    (!entry.description.is_empty()).then(|| {
        kopiur_api::recorded::truncate_utf8(&entry.description, DESCRIPTION_CAP_BYTES).to_string()
    })
}

/// The targeted status patch backfilling `recorded` (+ `snapshot.description`)
/// onto an existing CR for `entry`, or `None` when nothing should be written.
/// Pure. The contract that keeps this safe to run every scan:
///
/// - the CR must MATCH the entry (`status.snapshot.kopiaSnapshotID == entry.id`);
/// - `recorded` is written ONLY while absent (idempotent — the steady state
///   plans no write, so there is no status churn);
/// - description is added only when the CR lacks one and the entry has one
///   (capped, [`DESCRIPTION_CAP_BYTES`]);
/// - the patch touches ONLY these fields — in particular never the conditions
///   array, which a concurrent writer could otherwise clobber.
pub fn backfill_patch(entry: &SnapshotListEntry, cr: &Snapshot) -> Option<serde_json::Value> {
    let status = cr.status.as_ref()?;
    let info = status.snapshot.as_ref()?;
    if info.kopia_snapshot_id != entry.id {
        return None;
    }
    if status.recorded.is_some() {
        return None;
    }
    let kopiur_api::MetaTagDecode::Decoded(meta) = recorded_from_entry(entry) else {
        return None;
    };
    let mut patch = serde_json::json!({ "recorded": meta });
    if info.description.is_none()
        && let Some(d) = entry_description(entry)
    {
        patch["snapshot"] = serde_json::json!({ "description": d });
    }
    Some(patch)
}

/// Create one `origin: discovered` `Snapshot` CR for a listing entry.
/// `deletionPolicy` is FORCED to `Retain` (the operator never deletes a
/// discovered snapshot, §4.5); identity, timing, and size come from the kopia
/// listing so `kubectl kopiur snapshots list` shows real data for foreign rows.
/// `recorded` is the caller-decoded `kopiur-meta` metadata (decoded once in
/// [`scan`], where UnsupportedSchema/Malformed are aggregate-counted);
/// the entry's description is copied capped ([`DESCRIPTION_CAP_BYTES`]).
async fn materialize_discovered(
    ctx: &Context,
    owner: &OwnerReference,
    namespace: &str,
    repo_name: &str,
    repo_uid: &str,
    entry: &SnapshotListEntry,
    recorded: Option<&kopiur_api::RecordedSnapshotMeta>,
) -> Result<()> {
    let backup = discovered_snapshot(owner, namespace, repo_name, repo_uid, entry, recorded);
    let cr_name = backup.name_any();
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    // Create the CR; the discovered status is then PATCHed onto the subresource.
    match io::apply(&api, &cr_name, &backup).await {
        Ok(_) => {}
        Err(Error::Kube(kube::Error::Api(ae))) if ae.code == 409 => return Ok(()),
        Err(e) => return Err(e),
    }
    io::patch_status(
        &api,
        &cr_name,
        serde_json::to_value(backup.status.unwrap_or_default())?,
    )
    .await?;
    Ok(())
}

/// The `origin: discovered` `Snapshot` CR (spec, labels, status) that
/// [`materialize_discovered`] writes for `entry`. Pure, so the row [`rows_for`]
/// later reads back from it can be tested against the entry it came from.
fn discovered_snapshot(
    owner: &OwnerReference,
    namespace: &str,
    repo_name: &str,
    repo_uid: &str,
    entry: &SnapshotListEntry,
    recorded: Option<&kopiur_api::RecordedSnapshotMeta>,
) -> Snapshot {
    use kopiur_api::common::{DeletionPolicy, ResolvedIdentity};
    use kopiur_api::snapshot::{
        SnapshotInfo, SnapshotSpec, SnapshotStats, SnapshotStatus, SnapshotTiming,
    };
    use kopiur_api::{Origin, SnapshotPhase};

    // CR name: stable from the (short) snapshot id, namespaced under the repo.
    let short = entry.id.chars().take(16).collect::<String>();
    let cr_name = format!("{repo_name}-disc-{short}");

    let mut labels = BTreeMap::new();
    labels.insert(
        ORIGIN_LABEL.to_string(),
        Origin::Discovered.label_value().to_string(),
    );
    labels.insert(REPOSITORY_UID_LABEL.to_string(), repo_uid.to_string());
    labels.insert(SNAPSHOT_ID_LABEL.to_string(), entry.id.clone());

    let mut backup = Snapshot::new(
        &cr_name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            // Forced Retain for discovered (webhook would reject otherwise).
            deletion_policy: Some(DeletionPolicy::Retain),
            // Discovered snapshots have no owning schedule; the webhook rejects
            // this field being set at all for origin: discovered.
            on_schedule_delete: None,
            // Discovered snapshots are not pinned by the operator.
            pin: false,
            mover: None,
            // Discovered snapshots never carry a templated description (out
            // of scope for M4 — description is per-invocation only).
            description: None,
        },
    );
    backup.metadata = io::child_meta(&cr_name, namespace, labels, Some(owner.clone()));
    backup.status = Some(SnapshotStatus {
        phase: Some(SnapshotPhase::Discovered),
        origin: Some(Origin::Discovered),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: entry.id.clone(),
            identity: ResolvedIdentity {
                username: entry.source.user_name.clone(),
                hostname: entry.source.host.clone(),
                source_path: Some(entry.source.path.clone()),
            },
            description: entry_description(entry),
        }),
        timing: Some(SnapshotTiming {
            start_time: Some(entry.start_time.to_rfc3339()),
            end_time: Some(entry.end_time.to_rfc3339()),
            duration_seconds: Some((entry.end_time - entry.start_time).num_seconds()),
        }),
        stats: Some(SnapshotStats {
            size_bytes: i64::try_from(entry.stats.total_size).ok(),
            ..Default::default()
        }),
        recorded: recorded.cloned(),
        ..Default::default()
    });
    backup
}

#[cfg(test)]
mod tests;
