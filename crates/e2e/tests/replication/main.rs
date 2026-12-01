//! e2e: `RepositoryReplication` mirrors a source filesystem repo to a second
//! filesystem repo on a schedule via `kopia repository sync-to` (ADR-0005 §13(d)).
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
use k8s_openapi::api::core::v1::ConfigMap;

use kopiur_api::{Repository, RepositoryReplication};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};

mod convergence_order;
mod mirroring;
mod on_demand;
