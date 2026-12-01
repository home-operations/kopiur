//! e2e: repository/restore lifecycle behaviors — Restore `target.populator: {}`
//! (ADR-0005 §9), `mode: ReadOnly` (§11), and kstatus `Ready` for `kubectl wait`
//! (§2).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;
use common::*;

use kube::Api;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use k8s_openapi::api::events::v1::Event;
use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, builders, default_timeout, poll_interval,
    scrape_controller_metrics, wait, wait_until,
};

mod access_and_credentials;
mod continue_empty;
mod populator;
mod status_and_parameters;
