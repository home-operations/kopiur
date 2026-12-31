use super::*;

// The parent module's dependencies (and its now submodule-private helpers),
// which `use super::*` reached before the split into per-responsibility
// submodules.
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use kopiur_api::cluster_repository::AllowedNamespaces;
use kopiur_api::common::{CatalogBounds, CatalogRetain, ForeignSnapshots};
use kopiur_api::repository::RepositoryRoute;
use kopiur_api::{HostClass, Snapshot, classify_hostname};
use kopiur_kopia::{SnapshotListEntry, SnapshotSource};
use kopiur_mover::bootstrap::BootstrapResult;

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};
use crate::error::Error;

use super::coverage::partial_remedy;
use super::expiry::{ExpiryDelete, ExpiryTally, classify_expiry_delete};
use super::materialize::{discovered_snapshot, entry_description};

use kopiur_kopia::SnapshotStats;

fn entry(id: &str, identity: (&str, &str, &str), end: DateTime<Utc>) -> SnapshotListEntry {
    SnapshotListEntry {
        id: id.into(),
        source: SnapshotSource {
            user_name: identity.0.into(),
            host: identity.1.into(),
            path: identity.2.into(),
        },
        description: String::new(),
        start_time: end - chrono::Duration::seconds(60),
        end_time: end,
        stats: SnapshotStats::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

fn row(name: &str, id: &str, end: Option<DateTime<Utc>>) -> CatalogRow {
    CatalogRow {
        namespace: "ns".into(),
        name: name.into(),
        snapshot_id: id.into(),
        end_time: end,
        identity: None,
        host: None,
    }
}

/// A row that records its identity, like every row `materialize_discovered`
/// writes.
fn id_row(
    name: &str,
    id: &str,
    identity: (&str, &str, &str),
    end: Option<DateTime<Utc>>,
) -> CatalogRow {
    CatalogRow {
        identity: Some(identity_key_parts(identity.0, identity.1, identity.2)),
        host: Some(policy_host(identity.1)),
        ..row(name, id, end)
    }
}

/// Direct storage, where every recorded hostname is the policy's.
fn direct() -> RepositoryRoute {
    crate::test_fixtures::direct_repo().route().unwrap()
}

fn policy_host(hostname: &str) -> PlacementHost {
    PlacementHost::Policy(hostname.into())
}

/// The namespaces a direct repository's scan asks about.
fn candidates(
    listing: &[SnapshotListEntry],
    rows: &[CatalogRow],
    cluster: Option<&str>,
) -> Vec<String> {
    candidate_namespaces(&direct(), listing, rows, cluster)
        .into_iter()
        .collect()
}

/// [`plan_placements`] on direct storage.
fn run_pass(
    listing: &[SnapshotListEntry],
    rows: &[CatalogRow],
    cluster: Option<&str>,
    foreign: ForeignSnapshots,
    placement: &Placement<'_>,
    ns_allowed: &BTreeMap<String, bool>,
) -> PlacementPass {
    plan_placements(
        &direct(),
        listing,
        rows,
        cluster,
        foreign,
        placement,
        ns_allowed,
    )
}

fn decisions_by_name(pass: &PlacementPass) -> Vec<(&str, &PlacementDecision)> {
    pass.decisions.iter().map(|(h, d)| (h.name(), d)).collect()
}

/// Membership unknown (an old mover's truncated result).
fn partial() -> ListingCoverage {
    ListingCoverage::Partial {
        reason: PartialReason::MoverTooOld,
    }
}

/// `Capped` coverage whose digest holds exactly `ids`.
fn capped<'a>(ids: impl IntoIterator<Item = &'a str>) -> ListingCoverage {
    use kopiur_mover::digest::{DIGEST_BUDGET_BYTES, SnapshotIdDigest};
    ListingCoverage::Capped {
        present: SnapshotIdDigest::build(ids, 0x5eed, DIGEST_BUDGET_BYTES)
            .unwrap()
            .decode()
            .unwrap(),
    }
}

fn t(mins_ago: i64) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::minutes(mins_ago)
}

fn ids<'a>(plan: &'a CatalogPlan<'_>) -> Vec<&'a str> {
    plan.create.iter().map(|e| e.id.as_str()).collect()
}

fn expired<'a>(plan: &'a CatalogPlan<'_>) -> Vec<&'a str> {
    plan.expire.iter().map(|(_, n)| n.as_str()).collect()
}

/// Plan both ways and return `(sorted creates, sorted expires)`.
#[allow(clippy::too_many_arguments)]
fn plan_ids(
    rows: &[CatalogRow],
    produced: &BTreeSet<String>,
    foreign: &BTreeSet<String>,
    row_foreign: &BTreeSet<String>,
    listing: &[SnapshotListEntry],
    coverage: &ListingCoverage,
    retain: Option<&CatalogRetain>,
    now: DateTime<Utc>,
) -> (Vec<String>, Vec<String>) {
    let plan = plan_catalog(
        rows,
        produced,
        foreign,
        row_foreign,
        listing,
        coverage,
        retain,
        now,
    );
    let mut c: Vec<String> = ids(&plan).into_iter().map(String::from).collect();
    let mut e: Vec<String> = expired(&plan).into_iter().map(String::from).collect();
    c.sort_unstable();
    e.sort_unstable();
    (c, e)
}

// --- coverage_for: what a bootstrap result's listing speaks for ----------

mod coverage;

mod absence_expiry;
mod bootstrap_create;
mod entry_rejection;
mod foreign_ignored;
mod golden_direct;
mod login_placement;
mod placement;
mod placement_pass;
mod plan_catalog;
mod recorded_metadata;
mod recycle_gates;
mod row_bookkeeping;
mod row_extraction;
mod scan_due;
mod stream_entries;
