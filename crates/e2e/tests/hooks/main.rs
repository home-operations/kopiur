//! e2e: `SnapshotPolicy.spec.hooks` (ADR §4.8) — its own shard (`bins: "hooks"`).
//!
//! Hooks were a fully INERT CRD surface before this milestone: the API,
//! webhook schema, and docs all existed, but the controller never read
//! `spec.hooks`. These scenarios prove each hook form against a live operator,
//! and prove ORDERING by data: a pre-hook writes a sentinel file into the
//! source PVC, and the backup must capture it — restore + read it back, so a
//! hook that ran late (or not at all) fails the test even if everything
//! "succeeded".
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skip gracefully off-cluster.
//! Driven by `mise run //crates/e2e:test` (isolated `hooks` repo subpath). There
//! are two httpRequest scenarios: one aims the hook at the WebDAV fixture and
//! rounds the request body back out of it, the other aims at the `Need::HttpEcho`
//! fixture and verifies the hook's `headers` reached the receiver — a separate
//! fixture because WebDAV stores a body but can't echo request headers.

#![cfg(all(unix, feature = "e2e"))]

use kopiur_e2e::common;

use common::{
    cr, ensure_repo, repository_json, snapshot_json, snapshot_policy_json, status_json,
    wait_condition, wait_phase,
};
use kube::api::{DeleteParams, ListParams, LogParams, PostParams};
use kube::{Api, Client};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;

use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, builders, consts, default_timeout, poll_interval, wait, wait_until,
};

mod http_hooks;
mod post_hook_arming;
mod pre_hooks;

const SUBPATH: &str = "hooks";
const REPO: &str = "e2e-hooks-repo";

/// Repository + the test's own DYNAMIC source PVC (never the shared `e2e-src` —
/// hook sentinels written there would contaminate other shards' content
/// assertions), seeded with one base file so the snapshot is never empty.
async fn ensure_hooks_world(client: &Client, src_pvc: &str) {
    ensure_repo(client, SUBPATH).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            &cr(repository_json(REPO, SUBPATH, serde_json::json!({}))),
        )
        .await;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("hooks Repository should reach Ready");

    use kopiur_e2e::apply::{Fixture, apply_all};
    let fixtures: Vec<Fixture> = vec![builders::dynamic_pvc(E2E_NAMESPACE, src_pvc, "1Gi").into()];
    apply_all(client, &fixtures).await.expect("source PVC");
    let seeder = format!("{src_pvc}-seed");
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(&seeder).await.ok().flatten().is_none() {
        let pod = builders::one_shot_pod(
            E2E_NAMESPACE,
            &seeder,
            &["sh", "-c", "echo base > /data/base.txt"],
            &[(src_pvc, "/data")],
        );
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait::pod_succeeded(client, E2E_NAMESPACE, &seeder)
        .await
        .expect("source seeder pod should succeed");
}
