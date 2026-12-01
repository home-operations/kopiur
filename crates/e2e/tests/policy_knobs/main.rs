//! e2e: SnapshotPolicy "knob" surfaces that previously had no end-to-end guard —
//! `errorHandling.ignoreFileErrors` (against a REAL unreadable file), the
//! `compression` / `upload` tuning (asserted at the controller→mover work-spec
//! contract, the seam where a regression would silently drop them while the
//! snapshot still succeeded), and the default `files.ignoreRules` OS-artifact
//! exclude set (task PR4 — proven against a REAL `lost+found` dir end to end),
//! and a rule REMOVED from `files.ignoreRules` no longer excluding its path on
//! the next snapshot (#681).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skip gracefully off-cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

use common::{
    cr, ensure_repo, observed_snapshot_count, repository_json, snapshot_json, snapshot_policy_json,
    wait_for_work_spec_json, wait_phase,
};
use kube::api::{DeleteParams, PostParams};
use kube::{Api, Client};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;

use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, builders, consts, wait};

mod file_access;
mod ignore_rules;
mod mover_contract;

const SUBPATH: &str = "errh";
const REPO: &str = "e2e-knobs-repo";

async fn ensure_knobs_repo(client: &kube::Client) {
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
        .expect("knobs repository should reach Ready");
}
