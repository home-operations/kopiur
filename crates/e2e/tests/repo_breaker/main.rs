//! e2e: the repository circuit breaker (#345).
//!
//! The incident this guards: a backend outage (Garage down for hours) while the
//! probe-less operator kept launching scheduled backups produced **53 Failed
//! Snapshot CRs and 23 dead mover Jobs** against one repository. The breaker
//! closes that hole: past `spec.health.probe.failureThreshold` consecutive
//! failed connects (default `onFailure: Degrade`) the repository moves to
//! `Degraded` (`BackendReachable=False`, `Ready=False`), every consumer gate
//! closes (scheduled Snapshots park `Pending`, bounded at one by
//! `concurrencyPolicy: Forbid`), and recovery is automatic: the strict retry
//! loop re-connects on a 120s→600s backoff and ANY successful connect heals the
//! repository back to `Ready`, at which point the pinned stale slot fires its
//! one catch-up backup.
//!
//! ## Outage mechanism — Service-selector break, NOT MinIO scale-down
//!
//! MinIO's `/data` is an `emptyDir`: scaling the Deployment to 0 would WIPE the
//! repository, so recovery could never pass (and a wipe is the `Vanished`
//! escalation path, terminal by design — not the outage arc this file tests).
//! Instead the `minio` Service's selector is patched to a non-matching label
//! (`app: minio-offline`) → endpoints empty → `kopia repository connect` gets
//! connection refused → classifies `RepositoryUnavailable`. Patching the
//! selector back to `app: minio` restores the backend with all data intact.
//!
//! Breaking the selector takes down MinIO for the whole cluster, so this binary
//! OWNS its CI shard (see the shard-ownership convention in
//! `crates/e2e/src/lib.rs`) and both repositories (Degrade-mode + the
//! Alert-mode opt-out) ride the SAME outage window inside ONE test function —
//! two `#[tokio::test]`s would race each other's break/heal.
//!
//! ## Restores ride the same outage (#813)
//!
//! A restore launched into this outage used to fail for good. The restore
//! assertions live in [`RestoreOutage`] and are called at four points of the ONE
//! outage window below, for the same reason the two repositories share it:
//!
//! * **before**: a populator `Restore` fills one PVC, so it is "already used";
//! * **just after the break**, while the repository still reads `Ready`: a
//!   direct `Restore` and a new claim both launch a mover that fails at connect.
//!   Each must go back to `Pending` with `status…retry.attempts >= 1`, never rest
//!   at `Failed`. Two more direct restores prove the off switch
//!   (`onRepositoryUnavailable: Fail`) and the cap (`maxAttempts: 1`);
//! * **while `Degraded`**: a third claim on the already-used populator is held
//!   (`RepositoryNotReady`, no mover Job). This is the exact case in the issue;
//! * **after the heal**: every one of them finishes on its own.
//!
//! The populator steps need a populator-aware CSI class and skip without one
//! (hard-fail under `KOPIUR_E2E_REQUIRE_CSI=1`, which this shard sets).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Service};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};

use common::cr;
use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, scrape_controller_metrics,
    wait_until,
};

mod backup_outage;
mod restore_outage;
use restore_outage::*;

const REPO: &str = "e2e-breaker-repo";
const SCHEDULE: &str = "e2e-breaker-sched";

/// The label a `SnapshotSchedule` stamps on every Snapshot it produces (and the
/// backup mover Jobs inherit via the Snapshot's `run_labels`). A wire-contract
/// literal, same as `common::WORK_SPEC_ENV`: a rename in the controller must
/// fail this suite.
const SCHEDULE_LABEL: &str = "kopiur.home-operations.com/schedule";

/// An S3 `Repository` on `bucket` with a fast probe cadence (`interval: 30s`,
/// `failureThreshold: 2`) so the breaker trips within the e2e budget. The
/// Degrade-mode repo leaves `onFailure` absent to prove the DEFAULT is the
/// breaker; the Alert-mode repo passes `Some("Alert")` for the opt-out.
fn breaker_repository_json(
    name: &str,
    bucket: &str,
    on_failure: Option<&str>,
) -> serde_json::Value {
    let mut probe = serde_json::json!({
        "enabled": true,
        "interval": "30s",
        "failureThreshold": 2,
    });
    if let Some(mode) = on_failure {
        probe["onFailure"] = serde_json::json!(mode);
    }
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": bucket,
                "endpoint": consts::MINIO_ENDPOINT,
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": consts::SECRET_S3_CREDS, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": true },
            // The managed Maintenance would only add unrelated Jobs to count.
            "maintenance": { "enabled": false },
            "health": { "probe": probe }
        }
    })
}

fn status_value(repo: &Repository) -> serde_json::Value {
    serde_json::to_value(repo)
        .ok()
        .and_then(|v| v.get("status").cloned())
        .unwrap_or_default()
}

fn condition(status: &serde_json::Value, type_: &str, field: &str) -> Option<String> {
    status
        .get("conditions")?
        .as_array()?
        .iter()
        .find(|c| c.get("type").and_then(|t| t.as_str()) == Some(type_))
        .and_then(|c| c.get(field).and_then(|s| s.as_str()))
        .map(str::to_string)
}

/// Point the `minio` Service's selector at `app` via a merge patch. `"minio"`
/// matches the Deployment's pod label (endpoints populated); anything else
/// empties the endpoints — the outage.
async fn set_minio_selector(client: &Client, app: &str) -> anyhow::Result<()> {
    let services: Api<Service> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    services
        .patch(
            "minio",
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "selector": { "app": app } } })),
        )
        .await?;
    eprintln!("[repo_breaker] minio Service selector → app={app}");
    Ok(())
}

/// Phase population of the schedule's produced Snapshots (listed by the
/// schedule label, so manual/discovered rows never skew the counts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhaseCounts {
    succeeded: usize,
    failed: usize,
    /// Anything not yet terminal (Pending/Running/…): the Forbid bound applies here.
    nonterminal: usize,
}

/// Returns `kube::Error` (not `anyhow`) so it composes directly into
/// `wait_until` closures.
async fn phase_counts(backups: &Api<Snapshot>) -> Result<PhaseCounts, kube::Error> {
    let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={SCHEDULE}"));
    let list = backups.list(&lp).await?;
    let mut counts = PhaseCounts {
        succeeded: 0,
        failed: 0,
        nonterminal: 0,
    };
    for b in &list.items {
        let phase = serde_json::to_value(b)
            .ok()
            .and_then(|v| {
                v.pointer("/status/phase")
                    .and_then(|p| p.as_str().map(str::to_string))
            })
            .unwrap_or_default();
        match phase.as_str() {
            "Succeeded" => counts.succeeded += 1,
            "Failed" => counts.failed += 1,
            _ => counts.nonterminal += 1,
        }
    }
    Ok(counts)
}

/// Distinct UIDs of mover Jobs carrying the schedule label (backup runs for
/// this scenario's Snapshots). Finished Jobs may be TTL-reaped, so callers
/// accumulate UIDs across polls — a NEW uid during the open window means the
/// gate leaked a launch.
async fn schedule_job_uids(jobs: &Api<Job>) -> Result<BTreeSet<String>, kube::Error> {
    let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={SCHEDULE}"));
    let list = jobs.list(&lp).await?;
    Ok(list.items.iter().filter_map(|j| j.uid()).collect())
}

/// Sum the values of every `metric{...}` sample whose label set contains all of
/// `labels`. Test-local Prometheus-text parsing, same pattern as
/// `steady_state.rs::reconciliations_by_kind`.
fn metric_sum(text: &str, metric: &str, labels: &[(&str, &str)]) -> Option<f64> {
    let mut sum = None;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(&format!("{metric}{{")) else {
            continue;
        };
        let Some((label_str, value)) = rest.rsplit_once("} ") else {
            continue;
        };
        if !labels
            .iter()
            .all(|(k, v)| label_str.contains(&format!("{k}=\"{v}\"")))
        {
            continue;
        }
        if let Ok(v) = value.trim().parse::<f64>() {
            *sum.get_or_insert(0.0) += v;
        }
    }
    sum
}
