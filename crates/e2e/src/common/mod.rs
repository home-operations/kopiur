//! Shared helpers for the ADR-0004 / ADR-0005 reshape e2e scenarios.
//!
//! Used by many purpose-named test binaries (`mover_config`, `data_integrity`,
//! `repository_lifecycle`, `tenancy`, `verification`, `replication`, …). It lives in
//! the library rather than under `tests/` so a binary split into
//! `tests/<bin>/main.rs` + topic modules reaches it as `crate::common`;
//! `tests/common/mod.rs` re-exports it for binaries that still say `mod common;`.
//!
//! ## Repo isolation (load-bearing)
//!
//! The operator mounts a filesystem repo's PVC at `backend.path` AND runs
//! `kopia --path=backend.path`, so the PVC *root* IS the kopia repo. A `path` subdir
//! under one shared PVC therefore does NOT isolate repos — every scenario would
//! collide on the same kopia repo at the PVC root. So each scenario binds its OWN
//! per-`subpath` PV/PVC (over `/kopiur-e2e/repos/<subpath>`, seeded 0777 by the mise
//! `e2e-node-seed` task) via [`ensure_repo`], using the fixed in-pod mount path
//! [`consts::ISOLATED_REPO_PATH`]. Keep `REPO_SUBPATHS` (consts) and the node-seed
//! list in lockstep.

#![allow(dead_code)]

use kube::api::{DeleteParams, PostParams};
use kube::{Api, Client};
use serde::Serialize;
use serde::de::DeserializeOwned;

use k8s_openapi::api::batch::v1::Job;

use crate::{E2E_NAMESPACE, consts, default_timeout, poll_interval, wait_until};
use kopiur_api::{Repository, Snapshot, SnapshotPolicy};

mod csi_populator;
mod job_spec;
mod raw_kopia;
mod repository;
mod seeding;
mod waits;

pub use csi_populator::*;
pub use job_spec::*;
pub use raw_kopia::*;
pub use repository::*;
pub use seeding::*;
pub use waits::*;

/// The repository password Secret the chart-installed operator reads.
pub const CREDS_SECRET: &str = "kopia-creds";

/// Deserialize a CR from a JSON literal into its typed kube object.
pub fn cr<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("CR JSON deserializes into typed object")
}

/// Create `obj`, tolerating one left behind by a previous attempt at this test.
///
/// The `e2e` nextest profile retries a failed test IN PLACE
/// (`.config/nextest.toml`), and a failed attempt leaves its CRs in the cluster.
/// A bare `.expect("create")` therefore turns every retry into an instant
/// `AlreadyExists` panic whose message buries the real first failure. Every
/// other API error still panics — this tolerates exactly one reason, not "any
/// create problem".
pub async fn create_idempotent<K>(api: &Api<K>, obj: &K, what: &str)
where
    K: Clone + std::fmt::Debug + DeserializeOwned + Serialize,
{
    match api.create(&PostParams::default(), obj).await {
        Ok(_) => {}
        Err(kube::Error::Api(e)) if e.reason == "AlreadyExists" => {}
        Err(e) => panic!("{what}: {e}"),
    }
}
