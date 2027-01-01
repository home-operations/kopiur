//! Identity-aware placement: which namespace a discovered row lands in, and
//! the one pass that classifies every hostname of a scan.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_api::HostClass;
#[cfg(doc)]
use kopiur_api::classify_hostname;
use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::ForeignSnapshots;
use kopiur_api::repository::RepositoryRoute;
use kopiur_kopia::SnapshotListEntry;

use super::{CatalogRow, PlacementHost};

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
/// hostname, for the materialize loop in [`scan`](super::scan) to consult (it no longer does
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
/// under `cluster`. Thin helper so [`scan`](super::scan) knows exactly which (cached) `Namespace`
/// GETs to perform; [`plan_placements`] then takes the resolved answers as a plain
/// map, so it stays pure and unit-testable with a stub. Pure.
///
/// Also covers the hostnames of `rows` OUTSIDE the listing window
/// ([`out_of_window_row_hosts`]), which [`plan_placements`] classifies too.
pub fn candidate_namespaces(
    route: &RepositoryRoute,
    listing: &[SnapshotListEntry],
    rows: &[CatalogRow],
    cluster: Option<&str>,
) -> BTreeSet<String> {
    listing
        .iter()
        .map(|e| PlacementHost::of_entry(route, e))
        .chain(out_of_window_row_hosts(listing, rows).map(|(_, host)| host.clone()))
        .filter_map(|host| match host.classify(cluster) {
            HostClass::Bare { namespace } | HostClass::OwnCluster { namespace } => {
                Some(namespace.to_string())
            }
            HostClass::ForeignCluster { .. } => None,
        })
        .collect()
}

/// `(snapshot id, placement host)` of every row whose id is NOT in `listing`
/// (the window) and that records an identity. Pure.
pub fn out_of_window_row_hosts<'a>(
    listing: &[SnapshotListEntry],
    rows: &'a [CatalogRow],
) -> impl Iterator<Item = (&'a str, &'a PlacementHost)> {
    let listed: BTreeSet<&str> = listing.iter().map(|e| e.id.as_str()).collect();
    rows.iter().filter_map(move |r| {
        let host = r.host.as_ref()?;
        (!listed.contains(r.snapshot_id.as_str())).then_some((r.snapshot_id.as_str(), host))
    })
}

/// Outcome of the identity-aware placement pass ([`plan_placements`]) over a FULL
/// kopia listing — see the module docs for the pipeline this feeds into.
#[derive(Debug, Default)]
pub struct PlacementPass {
    /// Per-hostname decision the materialize loop in [`scan`](super::scan) consults.
    pub decisions: BTreeMap<PlacementHost, PlacementDecision>,
    /// Kopia ids of listing entries whose host decided [`PlacementDecision::ForeignIgnored`] —
    /// fed to [`plan_catalog`](super::plan_catalog) exactly like `produced_ids`.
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
    /// bare host treated as foreign (it carries no suffix), and for another user's
    /// snapshot ([`PlacementHost::Foreign`]).
    pub foreign_suffix_counts: BTreeMap<String, i64>,
    /// Snapshot ids of discovered rows OUTSIDE the listing window whose recorded
    /// hostname decided [`PlacementDecision::ForeignIgnored`] — the same decision
    /// their entry would get, so under `Capped`/`Partial` coverage such a row
    /// expires exactly as it would under a complete listing. Fed to
    /// [`plan_catalog`](super::plan_catalog); never counted in `foreign_count` (rows are not listing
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
    fn decide(&self, host: &PlacementHost) -> PlacementDecision {
        let class = host.classify(self.cluster);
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
    fn foreign_suffix(&self, host: &PlacementHost) -> Option<String> {
        match host.classify(self.cluster) {
            HostClass::ForeignCluster { suffix } => Some(suffix.to_string()),
            HostClass::Bare { .. } | HostClass::OwnCluster { .. } => None,
        }
    }
}

/// Run the identity-aware placement pass over a FULL kopia `listing`, BEFORE
/// [`plan_catalog`](super::plan_catalog) (see the module docs). Pure: `ns_allowed` is the tenancy-gate
/// answer for every [`candidate_namespaces`] entry, ALREADY resolved by the caller
/// (a cached `Namespace` GET + [`validate::validate_consumer_against_cluster_repo`](kopiur_api::validate::validate_consumer_against_cluster_repo)
/// for [`scan`](super::scan); a stub in tests) — no IO happens here.
///
/// `route` reads each recorded identity back to the policy's ([`PlacementHost`]).
///
/// `rows` outside the listing window are classified from their recorded hostname
/// with the same decision functions ([`PlacementPass::row_foreign_ignored_ids`]);
/// they add no entry to `decisions` (only listing entries are ever created).
pub fn plan_placements(
    route: &RepositoryRoute,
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
    let hosts: Vec<PlacementHost> = listing
        .iter()
        .map(|entry| PlacementHost::of_entry(route, entry))
        .collect();
    let mut decisions: BTreeMap<PlacementHost, PlacementDecision> = BTreeMap::new();
    let mut foreign_suffix_by_host: BTreeMap<&PlacementHost, Option<String>> = BTreeMap::new();
    for host in &hosts {
        if decisions.contains_key(host) {
            continue;
        }
        foreign_suffix_by_host.insert(host, rules.foreign_suffix(host));
        decisions.insert(host.clone(), rules.decide(host));
    }
    let row_foreign_ignored_ids = out_of_window_row_hosts(listing, rows)
        .filter(|(_, host)| match decisions.get(host) {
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
    for (entry, host) in listing.iter().zip(&hosts) {
        let Some(decision) = decisions.get(host) else {
            // Invariant: pass 1 above classified every distinct host in `listing`.
            // Never observed; defensive rather than a panic in a reconcile path.
            tracing::error!(
                host = host.name(),
                "no placement decision cached for a listing host (bug)"
            );
            continue;
        };
        let foreign_suffix = foreign_suffix_by_host.get(host).cloned().flatten();
        let is_foreign = foreign_suffix.is_some() || *decision == PlacementDecision::ForeignIgnored;
        if is_foreign {
            foreign_count += 1;
            let key = foreign_suffix.unwrap_or_else(|| host.name().to_string());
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
