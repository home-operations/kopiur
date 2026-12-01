//! e2e: first-class backup verification (ADR-0005 §4).
//!
//! - quick: `verification.quick` + `successExpr` drives a `kopia snapshot verify`
//!   mover Job and stamps `status.lastVerified`.
//! - deep: `verification.deep` drives a scratch-restore into `/scratch`. This is
//!   the regression guard for the production bug where the controller mounted
//!   nothing at `/scratch`, so the non-root mover's restore died with
//!   `mkdir /scratch: permission denied`. With `capacity`/`storageClassName`
//!   unset the scratch volume is an `emptyDir`; the run must succeed and stamp
//!   `status.lastVerified`.
//! - gate (GitHub #168): a brand-new policy with `verification` configured but
//!   NO backup yet must not spawn a verify Job (the mover would fail hard
//!   against an empty repository); the first verify catches up promptly once
//!   the first backup succeeds.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;
use common::*;

use std::time::Duration;

use kube::Api;
use kube::api::{ListParams, Patch, PatchParams, PostParams};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod deep_verify;
mod gating;
mod quick_verify;

/// Wait for a verify Job matching `selector`, then return its inline work-spec
/// env (`KOPIUR_WORK_SPEC`), parsed. Verify Job names are per-slot
/// (`<policy>-vfy-<q|d>-<unix_slot>`, [`crate::verify_job_name`] in the
/// controller), not deterministic like other mover Jobs, so the spec is read
/// from the FOUND Job. The spec rides the Job itself (#224 — no per-run
/// ConfigMap), and the Job outlives the slot by its TTL, so this never races
/// completion.
async fn verify_work_spec_json(client: &kube::Client, selector: &str) -> serde_json::Value {
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let job = wait_until(
        "verify mover Job created",
        default_timeout(),
        poll_interval(),
        || async {
            let lp = ListParams::default().labels(selector);
            Ok(jobs.list(&lp).await?.items.into_iter().next())
        },
    )
    .await
    .expect("a verify Job should be spawned");
    let raw = job
        .spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.containers.first())
        .and_then(|c| c.env.as_ref())
        .and_then(|env| env.iter().find(|e| e.name == "KOPIUR_WORK_SPEC"))
        .and_then(|e| e.value.clone())
        .expect("verify Job carries the inline work-spec env");
    serde_json::from_str(&raw).expect("work-spec env parses as JSON")
}
