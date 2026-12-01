//! e2e: `SnapshotPolicy.spec.repositories` multi-repository fan-out (issue
//! #368 Feature B) — one recipe, N repositories, one `Snapshot` CR + one mover
//! Job per (slot × repository), its own CI shard (`bins: "multi_repository"`).
//!
//! What these scenarios prove against a live operator:
//!
//! * the flagship fan-out: a schedule slot against a two-repository policy
//!   mints TWO children carrying the `-repo-<rslug>-` name marker and a
//!   NORMALIZED `spec.repository` pin, each reaching `Succeeded` with its own
//!   kopia manifest in its own repository (verifier-proven), plus the policy's
//!   multi-repo status surface (`repositorySummary`, per-repo
//!   `resolved.repositories` identities, per-repo verification entries and the
//!   MIN-folded flat `lastVerified`);
//! * per-repo GFS retention: `keepLatest: 1` keeps one CR + one manifest PER
//!   repository (2 total), never one overall — the silent-data-loss guard;
//! * partial progress: with repository B broken, its child parks non-terminal
//!   (`Pending` / `RepositoryNotReady`) while repository A's child succeeds,
//!   the policy raises `RepositoriesReady=False` naming B, and recovery drains
//!   the parked child and clears the gate;
//! * `fromPolicy` restore selection: refused without `spec.repository`,
//!   completes against the selected member's OWN manifest, refused for a
//!   non-member;
//! * admission refusals: an unpinned manual child of a multi-repo policy, a
//!   non-member pin, and `hooks` × `repositories` (which names
//!   `SnapshotReplication` as the supported alternative).
//!
//! NOT asserted here, deliberately: `kubectl kopiur`-level views (`snapshot
//! now`, `snapshots list --repository`) — the plugin flows are covered by
//! tests/cli.rs's shard; these scenarios assert the CR fields the CLI renders.
//! Produced fan-out children carry NO `REPOSITORY_UID_LABEL` (only
//! discovered/adopted/replicated rows do — verified against the mint site,
//! `create_scheduled_backup`); per-repo addressing is the `spec.repository`
//! pin, and that is what is asserted.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;
use common::*;

use std::collections::{BTreeMap, BTreeSet};

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};

use k8s_openapi::api::batch::v1::Job;

use kopiur_api::consts::{CONFIG_LABEL, ORIGIN_LABEL};
use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod backup;
mod per_repository;
mod restore_selection;

/// A cron that never fires inside a test window; paired with `runOnCreate` it
/// yields EXACTLY ONE slot, so per-repo child/manifest counts stay exact.
const NEVER_CRON: &str = "0 0 1 1 *";

/// A `SnapshotSchedule` for `policy` that fires exactly once (`runOnCreate` +
/// a Jan-1-only cron).
fn one_shot_schedule_json(name: &str, policy: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": policy },
            "schedule": { "cron": NEVER_CRON, "runOnCreate": true }
        }
    })
}

/// The `Snapshot` CRs a policy produced, by its config label.
async fn children_of(client: &Client, policy: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    api.list(&ListParams::default().labels(&format!("{CONFIG_LABEL}={policy}")))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// The kopia snapshot id recorded on a `Snapshot` (`status.snapshot.kopiaSnapshotID`).
fn kopia_id(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// A child's `spec.repository` pin name (`""` when unpinned).
fn pin_name(s: &Snapshot) -> String {
    s.spec
        .repository
        .as_ref()
        .map(|r| r.name.clone())
        .unwrap_or_default()
}

/// Assert an error is an admission-webhook denial whose message carries
/// `needle` — the same denial-source discipline as tests/webhook/, plus the
/// actionable-fragment check so the what/why/fix text cannot silently rot.
fn assert_admission_denied(err: &kube::Error, needle: &str, ctx: &str) {
    let msg = err.to_string();
    assert!(
        msg.contains("denied the request") || msg.to_lowercase().contains("admission"),
        "{ctx}: the rejection should come from the admission webhook, got: {msg}"
    );
    assert!(
        msg.contains(needle),
        "{ctx}: the denial must contain {needle:?}, got: {msg}"
    );
}

/// Create a Ready namespaced filesystem `Repository` over its own isolated
/// `subpath` (shared `kopia-creds` password).
async fn ensure_ready_repo(client: &Client, name: &str, subpath: &str) {
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json(name, subpath, serde_json::json!({}))),
        "create Repository",
    )
    .await;
    wait_phase(&repos, name, "Ready")
        .await
        .unwrap_or_else(|e| panic!("repository {name} should bootstrap to Ready: {e}"));
}

/// Create a multi-repo policy over `[repo_a, repo_b]` and READ IT BACK,
/// asserting the `repositories` field actually landed on the stored CR — the
/// E2e-overlay/pruned-schema guard (a policy that quietly lost the field would
/// mint ONE child and fail far from the real fault).
async fn ensure_multi_policy(
    client: &Client,
    name: &str,
    repo_a: &str,
    repo_b: &str,
    extra_spec: serde_json::Value,
) -> Api<SnapshotPolicy> {
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &policies,
        &cr(multi_repo_policy_json(
            E2E_NAMESPACE,
            name,
            &[repo_a, repo_b],
            extra_spec,
        )),
        "create multi-repository SnapshotPolicy",
    )
    .await;
    let stored = policies.get(name).await.expect("read back the policy");
    let names: Vec<&str> = stored
        .spec
        .repositories
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![repo_a, repo_b],
        "the stored policy must carry spec.repositories in order (field pruned or \
         overlay dropped otherwise)"
    );
    policies
}

/// A pinned manual `Snapshot` against `policy`: [`snapshot_json`] (config label
/// included, so retention sees it) plus the `spec.repository` member pin the
/// webhook requires for a multi-repo child.
fn pinned_snapshot_json(
    name: &str,
    policy: &str,
    repo: &str,
    extra: serde_json::Value,
) -> Snapshot {
    let mut spec = serde_json::json!({ "repository": { "kind": "Repository", "name": repo } });
    if let (serde_json::Value::Object(s), serde_json::Value::Object(more)) = (&mut spec, extra) {
        s.extend(more);
    }
    cr(snapshot_json(E2E_NAMESPACE, name, policy, spec))
}
