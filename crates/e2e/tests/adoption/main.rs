//! e2e: the **snapshot-adoption** story end-to-end (fixes #210) — a discovered
//! catalog entry whose kopia identity matches a live `SnapshotPolicy` is
//! *adopted* (re-attached as an `origin: adopted` `Snapshot` carrying the policy's
//! config label), then governed by GFS retention like any produced backup, instead
//! of sitting in the catalog forever.
//!
//! Scenario 1 (`policy_recreate_adopts_and_prunes_history`) is THE #210 acceptance
//! test: it delete-then-recreates a policy over real backdated history and proves
//! the recreated policy hands-off (a) requests an on-demand catalog scan, (b)
//! rediscovers the retained kopia snapshots, (c) adopts the identity-matching ones,
//! and (e) — the assertion that would have FAILED before this branch — actually
//! prunes kopia-side history down to the recreated policy's `keepLatest: 1`, while a
//! NON-matching seeded snapshot stays a forced-Retain `discovered` row (its kopia
//! data untouched). Scenario 2 proves the `catalog.adoption: Ignore` opt-out leaves
//! matching rows discovered. Scenario 3 proves cross-namespace `ClusterRepository`
//! adoption (the cluster-wide-LIST guard). Scenario 4 proves the Phase-2
//! `kopiur-meta` loop: the recorded backup-time mover identity + description ride
//! the kopia snapshot itself, survive CR deletion, come back on the adopted row,
//! and the scan BACKFILLS `status.recorded` onto rows that lack it. Scenario 5 is
//! the "stay quiet" regression guard for the REMOVED `NoAdoptableHistory` warning:
//! a NEW zero-history policy sitting beside a RETIRED policy's foreign-identity
//! discovered rows must publish no warning, adopt nothing, and record the outcome
//! as neutral counters on `status.adoption`.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skip gracefully off-cluster.

#![cfg(all(unix, feature = "e2e"))]

use kopiur_e2e::common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};

use k8s_openapi::api::events::v1::Event as EventsV1;

use kopiur_api::consts::{CONFIG_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL, SCHEDULE_LABEL};
use kopiur_api::{ClusterRepository, Repository, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::builders::SeedStep;
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};

use common::{
    cr, ensure_repo, observed_snapshot_count, repository_json, snapshot_json, snapshot_policy_json,
    status_json, wait_phase,
};

mod cluster_repository;
mod foreign_history;
mod opt_out;
mod policy_recreate;
mod recorded_meta;
mod retain_policy;

// --- Wire-contract literals mirrored from the CONTROLLER crate --------------------
// The e2e crate does not depend on `kopiur-controller`, so the on-demand catalog-scan
// annotation and the adoption Event reason are DELIBERATE literals here — the same
// pattern `common::WORK_SPEC_ENV` / the batch-delete labels use: an accidental rename
// in the controller must fail THIS suite at runtime (these are a wire contract these
// scenarios read). `crate::consts::{CATALOG_SCAN_REQUESTED_ANNOTATION, SNAPSHOTS_ADOPTED_REASON}`.
const CATALOG_SCAN_REQUESTED_ANNOTATION: &str =
    "kopiur.home-operations.com/catalog-scan-requested-at";
const SNAPSHOTS_ADOPTED_REASON: &str = "SnapshotsAdopted";

// --- shared helpers ---------------------------------------------------------------

/// A `SnapshotSchedule` firing `policy` on `cron` with `runOnCreate`.
fn schedule_json(name: &str, policy: &str, cron: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": policy },
            "schedule": { "cron": cron, "runOnCreate": true }
        }
    })
}

/// The kopia snapshot id recorded on a `Snapshot` (`status.snapshot.kopiaSnapshotID`),
/// or `""` if absent.
fn kopia_id(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// The `status.origin` recorded on a `Snapshot`, or `""` if absent.
fn status_origin(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/origin")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// The `username@hostname:sourcePath` identity recorded on a discovered/adopted row.
fn row_identity(s: &Snapshot) -> String {
    let v = serde_json::to_value(s).unwrap_or_default();
    let id = v
        .pointer("/status/snapshot/identity")
        .cloned()
        .unwrap_or_default();
    format!(
        "{}@{}:{}",
        id.get("username").and_then(|x| x.as_str()).unwrap_or(""),
        id.get("hostname").and_then(|x| x.as_str()).unwrap_or(""),
        id.get("sourcePath").and_then(|x| x.as_str()).unwrap_or(""),
    )
}

/// This repository's discovered rows in `ns`, via the dedup labels the catalog scan
/// stamps (`origin=discovered` + the repository UID).
async fn discovered_rows(client: &Client, ns: &str, repo_uid: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), ns);
    let selector = format!("{ORIGIN_LABEL}=discovered,{REPOSITORY_UID_LABEL}={repo_uid}");
    api.list(&ListParams::default().labels(&selector))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// A policy's config-labeled `Snapshot` CRs in `ns`.
async fn config_labeled(client: &Client, ns: &str, policy: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), ns);
    api.list(&ListParams::default().labels(&format!("{CONFIG_LABEL}={policy}")))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// Whether an `events.k8s.io/v1` Event with `reason` regarding `kind`/`name` exists
/// in `ns`. The event outlives the object, so it stays queryable after a CR delete.
async fn event_exists(client: &Client, ns: &str, reason: &str, kind: &str, name: &str) -> bool {
    let events: Api<EventsV1> = Api::namespaced(client.clone(), ns);
    let list = match events.list(&ListParams::default()).await {
        Ok(l) => l,
        Err(_) => return false,
    };
    list.items.iter().any(|e| {
        e.reason.as_deref() == Some(reason)
            && e.regarding
                .as_ref()
                .is_some_and(|r| r.kind.as_deref() == Some(kind) && r.name.as_deref() == Some(name))
    })
}

/// The repository's live `catalog-scan-requested-at` annotation value, if any.
async fn scan_requested_annotation(repos: &Api<Repository>, name: &str) -> Option<String> {
    repos
        .get_opt(name)
        .await
        .ok()
        .flatten()
        .and_then(|r| {
            r.annotations()
                .get(CATALOG_SCAN_REQUESTED_ANNOTATION)
                .cloned()
        })
        .filter(|v| !v.is_empty())
}

/// Run a foreign kopia seeder to completion.
async fn run_seeder(client: &Client, name: &str, steps: &[SeedStep<'_>]) {
    kopiur_e2e::apply::run_foreign_seeder(client, E2E_NAMESPACE, name, steps)
        .await
        .expect("foreign kopia seeder");
}
