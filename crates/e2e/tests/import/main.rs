//! e2e: **importing an existing kopia repository** — repositories and snapshots
//! created by RAW kopia (never by kopiur), then adopted via a `Repository` /
//! `ClusterRepository` with `create.enabled: false`.
//!
//! These scenarios are the heart of "kopia-native": a repository written by a
//! previous cluster, a workstation, or plain `kopia` CLI must surface its
//! snapshots as `origin: discovered` `Snapshot` CRs with the FOREIGN identity
//! intact, restore byte-for-byte, never lose data when a discovered CR is
//! deleted (forced `Retain`), honor `catalog.retain` per identity, pick up
//! out-of-band snapshots on the `catalog.refreshInterval` cadence, and place
//! `ClusterRepository` discoveries in the namespace the identity hostname names.
//!
//! The foreign writer is `builders::foreign_kopia_pod` — raw `kopia` (the mover
//! image's binary) run as sequential initContainers against the e2e MinIO.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use k8s_openapi::api::core::v1::Pod;
use kube::api::{DeleteParams, Patch, PatchParams, PostParams};
use kube::{Api, ResourceExt};
use serde::de::DeserializeOwned;

use kopiur_api::{ClusterRepository, Repository, Restore, Snapshot};
use kopiur_e2e::builders::{self, SeedStep};
use kopiur_e2e::common::{cr, discovered_rows, row_identity, run_seeder, status_json, wait_phase};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait, wait_until,
};

mod catalog;
mod cluster_repository;
mod foreign_import;

/// An S3 `Repository` for the import scenarios: adopt-only by default
/// (`create.enabled` per `create`), managed maintenance OFF (the repo belongs to
/// a foreign writer — the import tests assert catalog behavior, not lease
/// takeover), optional `catalog` bounds.
fn import_repository_json(
    name: &str,
    bucket: &str,
    create: bool,
    catalog: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut spec = serde_json::json!({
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
        "create": { "enabled": create },
        "maintenance": { "enabled": false }
    });
    if let Some(c) = catalog {
        spec["catalog"] = c;
    }
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": spec
    })
}

/// Wait until this repository's `status.catalog.discoveredBackupCount` reaches
/// `want` exactly (counts can pass through intermediate values mid-scan).
async fn wait_discovered_count<K>(api: &Api<K>, name: &str, want: i64) -> anyhow::Result<()>
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_until(
        &format!("{name} discoveredBackupCount={want}"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(api, name).await;
            let n = s
                .get("catalog")
                .and_then(|c| c.get("discoveredBackupCount"))
                .and_then(|v| v.as_i64())
                .unwrap_or(-1);
            Ok((n == want).then_some(()))
        },
    )
    .await
}

/// A discovered row's `status.timing.endTime` (RFC3339), for newest/oldest picks.
fn row_end_time(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/timing/endTime")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}
