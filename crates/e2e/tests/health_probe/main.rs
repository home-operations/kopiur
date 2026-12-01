//! e2e: the backend health probe (`spec.health.probe`, default-on since #345).
//!
//! The wipe scenario proves the **`onFailure: Alert` opt-out contract**: after a
//! `Repository` is `Ready`, WIPING its backend out-of-band makes the probe raise
//! a `RepositoryVanished` alert — while the Alert-mode repository **stays
//! `Ready`** and is **never auto-recreated** (the pinned `uniqueId` is unchanged
//! and the backend stays empty). Never-recreate is the data-safety invariant the
//! whole design is built around, and it holds under EITHER `onFailure` mode —
//! under the default `Degrade` the same wipe instead opens the circuit breaker
//! (`Degraded`, then terminal `Failed` once the strict re-check confirms the
//! repository is gone); that arc is `crates/e2e/tests/repo_breaker.rs`.
//!
//! The last scenario in this file is the other half of that invariant (#435):
//! never-recreate is right, but a wiped repository still needs a documented way
//! back. A `Degrade`-mode `ClusterRepository` is wiped, parks terminal `Failed`
//! with `RepositoryReinitializeBlocked` (naming the exact `kubectl annotate`
//! command, and NOT the pre-#435 "set spec.create.enabled: true" — which was
//! already true), rejects a mismatched ack loudly, and re-initializes on the
//! right one.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::events::v1::Event as CoreEvent;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, ResourceExt};

use kopiur_api::{ClusterRepository, Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::builders::{self, SeedStep};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait, wait_until,
};

use kopiur_e2e::common;

mod alert_mode;
mod bootstrap_churn;
mod degrade_mode;

/// A `Repository` on a dedicated MinIO bucket with the health probe at a fast
/// cadence (`interval: 30s`, `failureThreshold: 1`) so the alert fires within
/// the e2e timeout, and `onFailure: Alert` — the wipe scenario tests the
/// alert-only OPT-OUT (the default is the `Degrade` circuit breaker since #345;
/// under it a wipe would escalate to terminal `Failed`, which
/// `repo_breaker.rs` covers). The churn guards below replace the whole
/// `health` block via [`churn_health_spec`], so this `onFailure` only shapes
/// the wipe scenario. `create.enabled: true` to prove Part A: even with create
/// on, a once-`Ready` repo is NEVER recreated on a vanish.
fn probe_repository_json(name: &str, bucket: &str) -> serde_json::Value {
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
            // The managed Maintenance is irrelevant here; keep the test focused.
            "maintenance": { "enabled": false },
            "health": {
                "probe": {
                    "enabled": true,
                    "interval": "30s",
                    "failureThreshold": 1,
                    "onFailure": "Alert"
                }
            }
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

/// Delete a leftover CR of the same name and wait for it to go (reused clusters).
async fn clear_leftover<K>(api: &Api<K>, name: &str)
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    if api.get_opt(name).await.expect("query leftover").is_some() {
        let _ = api.delete(name, &DeleteParams::default()).await;
        wait_until(
            &format!("leftover {name} is gone"),
            default_timeout(),
            poll_interval(),
            || async { Ok(api.get_opt(name).await?.is_none().then_some(())) },
        )
        .await
        .expect("leftover CR should delete");
    }
}

fn cluster_status_value(repo: &ClusterRepository) -> serde_json::Value {
    serde_json::to_value(repo)
        .ok()
        .and_then(|v| v.get("status").cloned())
        .unwrap_or_default()
}
